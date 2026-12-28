//! 看板交互状态机与渲染：纯内存，零 I/O。
//!
//! 这一层只接收 [`KanbanBoardSnapshot`] 与 [`KeyEvent`]，把用户意图翻译成
//! [`KanbanAction`]，由事件循环去执行。渲染只读快照，不碰 socket、
//! 不碰文件系统，因此可以用 `TestBackend` 完全离线验证。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::kanban_client::{BoardMode, KanbanBoardSnapshot, KanbanCardView, KanbanColumn};
use super::theme::TuiTheme;

/// 低于该宽度时从「4 列并排」降级为「单列 + 列标签条」。
const WIDE_LAYOUT_MIN_WIDTH: u16 = 100;

/// 用户在弹窗里触发的写操作意图。实际 I/O 由事件循环执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KanbanAction {
    /// 立即重新拉取快照。
    Refresh,
    /// 把当前项目看板开关切到目标值。
    ToggleSwitch { target_enabled: bool },
    /// 启动（必要时先安装）当前项目看板。
    StartProject,
    /// 停止当前项目看板，保留历史数据。
    StopProject,
    /// 请求合并一张卡。
    MergeRequest { card_id: String },
    /// 取消一张卡的合并排队。
    MergeCancel { card_id: String },
    /// 恢复卡住的合并锁；`target_state` 为 `None` 时沿用服务端默认。
    MergeRecover {
        card_id: String,
        action_id: String,
        target_state: Option<String>,
    },
}

/// 一次按键的处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KanbanKeyResult {
    /// 弹窗自己消化了这次按键。
    Handled,
    /// 关闭运行时弹窗。
    Close,
    /// 切到下一个 `RuntimeTab`。
    SwitchTab,
    /// 需要事件循环执行的异步操作。
    Action(KanbanAction),
}

/// 弹窗当前视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KanbanView {
    Board,
    Detail { card_id: String, scroll: usize },
}

/// 等待用户确认的写操作。
///
/// 变体名带 `Merge` 前缀是调用方的契约：事件循环按这些名字匹配后转成
/// [`KanbanAction`]。改名要同步改 `app.rs` 里的匹配点，所以这里对
/// `enum_variant_names` 做定点豁免，而不是改名。
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PendingConfirm {
    MergeRequest { card_id: String },
    MergeCancel { card_id: String },
    MergeRecover { card_id: String, action_id: String },
    StopProject,
}

/// 看板弹窗的全部内存状态。
#[derive(Debug)]
pub struct KanbanPopup {
    snapshot: Option<KanbanBoardSnapshot>,
    loading: bool,
    /// 0..4，对应 [`KanbanColumn::ALL`]。
    active_col: usize,
    /// 每一列各自记住的选中下标。
    col_selected: [usize; 4],
    show_all_done: bool,
    view: KanbanView,
    confirm: Option<PendingConfirm>,
    status: Option<String>,
}

impl KanbanPopup {
    /// 刚打开、还没有任何快照时的状态。
    pub fn new_loading() -> Self {
        Self {
            snapshot: None,
            loading: true,
            active_col: 0,
            col_selected: [0; 4],
            show_all_done: false,
            view: KanbanView::Board,
            confirm: None,
            status: None,
        }
    }

    /// 用新快照替换当前状态，并按 `card_id` 重新定位焦点。
    ///
    /// 刷新会清掉底栏的临时反馈（见 spec §4.2「下次刷新后可覆盖」）。焦点保持
    /// 规则见 spec §4.4：先按原选中 `card_id` 跨列重新定位；找不到就停在当前
    /// 列并把索引钳位到新长度，列变空也不 panic。
    pub fn apply_snapshot(&mut self, snapshot: KanbanBoardSnapshot) {
        let previous_selection = self.selected_card_id();
        let detail_card = match &self.view {
            KanbanView::Detail { card_id, .. } => Some(card_id.clone()),
            KanbanView::Board => None,
        };

        self.snapshot = Some(snapshot);
        self.loading = false;
        self.status = None;

        if let Some(id) = previous_selection
            && let Some((column, row)) = self.locate_card(&id)
        {
            self.active_col = column;
            self.col_selected[column] = row;
        }
        self.clamp_selections();

        // 详情页里的卡片被归档/删除后回到 Board，避免渲染不存在的卡片。
        if let Some(id) = detail_card
            && self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.find_card(&id))
                .is_none()
        {
            self.view = KanbanView::Board;
        }
    }

    /// 写操作之后紧跟的那次刷新。
    ///
    /// 与 [`Self::apply_snapshot`] 的唯一区别是**保留**底栏反馈：写操作的结果
    /// 与错误（「项目看板已关闭」「看板服务未运行…」「合并请求被拒绝：…」）由
    /// 事件循环先写入 `status`，紧接着同一个后台任务就会送回刷新后的快照。
    /// 若这次刷新也清空 `status`，两条事件会在同一帧被排空，用户连一帧都看不到
    /// 自己的操作结果。所以写操作后的刷新只更新数据，不动反馈；反馈仍由下一次
    /// 按键或下一次普通刷新（`r` / 3 秒轮询）清除。
    pub fn apply_snapshot_after_action(&mut self, snapshot: KanbanBoardSnapshot) {
        let status = self.status.take();
        self.apply_snapshot(snapshot);
        self.status = status;
    }

    /// 设置底栏反馈（会被下一次刷新覆盖）。
    pub fn set_status(&mut self, message: String) {
        self.status = Some(message);
    }

    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> KanbanKeyResult {
        // `Ctrl+Q` 是主循环的全局退出键，必须由调用方在调用本函数之前拦截；
        // 这里明确不把它当成 `q` 关闭，避免弹窗吞掉全局退出。
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
            return KanbanKeyResult::Handled;
        }

        // spec §4.2：底栏临时反馈可被下一次按键覆盖。先清空，再让本次按键的
        // 处理器按需写入新消息（`request_merge_for` 等仍能覆盖）。
        self.status = None;

        if self.confirm.is_some() {
            return self.handle_confirm(key);
        }

        match self.view.clone() {
            KanbanView::Board => self.handle_board_key(key),
            KanbanView::Detail { card_id, scroll } => self.handle_detail_key(key, card_id, scroll),
        }
    }

    pub fn is_detail_open(&self) -> bool {
        matches!(self.view, KanbanView::Detail { .. })
    }

    /// 测试专用：底栏反馈当前是什么。生产代码只写不读（渲染直接取字段）。
    #[cfg(test)]
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// 测试专用：是否还没拿到任何快照。
    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// 测试专用：当前快照是否已落地。
    #[cfg(test)]
    pub fn snapshot(&self) -> Option<&KanbanBoardSnapshot> {
        self.snapshot.as_ref()
    }

    // ---- 按键：确认态 ----

    fn handle_confirm(&mut self, key: KeyEvent) -> KanbanKeyResult {
        let Some(confirm) = self.confirm.clone() else {
            return KanbanKeyResult::Handled;
        };
        let cancel = matches!(key.code, KeyCode::Esc)
            || (matches!(key.code, KeyCode::Char('n'))
                && !key.modifiers.contains(KeyModifiers::CONTROL));
        match confirm {
            PendingConfirm::MergeRequest { card_id } => {
                if cancel {
                    self.confirm = None;
                    return KanbanKeyResult::Handled;
                }
                if matches!(key.code, KeyCode::Char('y')) {
                    self.confirm = None;
                    return KanbanKeyResult::Action(KanbanAction::MergeRequest { card_id });
                }
                KanbanKeyResult::Handled
            }
            PendingConfirm::MergeCancel { card_id } => {
                if cancel {
                    self.confirm = None;
                    return KanbanKeyResult::Handled;
                }
                if matches!(key.code, KeyCode::Char('y')) {
                    self.confirm = None;
                    return KanbanKeyResult::Action(KanbanAction::MergeCancel { card_id });
                }
                KanbanKeyResult::Handled
            }
            PendingConfirm::MergeRecover { card_id, action_id } => {
                let target_state = match key.code {
                    KeyCode::Char('y') | KeyCode::Char('1') => Some("done".to_string()),
                    KeyCode::Char('2') => Some("needs_you".to_string()),
                    _ => None,
                };
                if let Some(target_state) = target_state {
                    self.confirm = None;
                    return KanbanKeyResult::Action(KanbanAction::MergeRecover {
                        card_id,
                        action_id,
                        target_state: Some(target_state),
                    });
                }
                if cancel {
                    self.confirm = None;
                }
                KanbanKeyResult::Handled
            }
            PendingConfirm::StopProject => {
                // `[y/N]` 里的大写 `N` 是「默认不」的承诺:回车必须等于拒绝。
                // 只认 `y` 会让回车落进下面的 `Handled` 而无事发生——用户按了回车,
                // 界面毫无反应,只能以为按键丢了。
                if cancel || matches!(key.code, KeyCode::Enter) {
                    self.confirm = None;
                    return KanbanKeyResult::Handled;
                }
                if matches!(key.code, KeyCode::Char('y')) {
                    self.confirm = None;
                    self.status = Some("正在停止当前项目看板...".to_string());
                    return KanbanKeyResult::Action(KanbanAction::StopProject);
                }
                KanbanKeyResult::Handled
            }
        }
    }

    // ---- 按键：Board ----

    fn handle_board_key(&mut self, key: KeyEvent) -> KanbanKeyResult {
        match key.code {
            KeyCode::Tab => KanbanKeyResult::SwitchTab,
            KeyCode::Left | KeyCode::Char('h') => {
                self.move_column(-1);
                KanbanKeyResult::Handled
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.move_column(1);
                KanbanKeyResult::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_row(-1);
                KanbanKeyResult::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_row(1);
                KanbanKeyResult::Handled
            }
            KeyCode::Enter => {
                if let Some(card_id) = self.selected_card_id() {
                    self.view = KanbanView::Detail { card_id, scroll: 0 };
                }
                KanbanKeyResult::Handled
            }
            KeyCode::Char('r') => KanbanKeyResult::Action(KanbanAction::Refresh),
            KeyCode::Char('t') => self.toggle_switch(),
            KeyCode::Char('s') => self.request_start(),
            KeyCode::Char('X') => self.request_stop(),
            KeyCode::Char('m') => self.request_merge_for_selection(),
            KeyCode::Char('R') => self.request_recover(),
            KeyCode::Char('a') => {
                self.show_all_done = !self.show_all_done;
                self.clamp_selections();
                KanbanKeyResult::Handled
            }
            KeyCode::Esc => KanbanKeyResult::Close,
            KeyCode::Char('q') => KanbanKeyResult::Close,
            _ => KanbanKeyResult::Handled,
        }
    }

    // ---- 按键：Detail ----

    fn handle_detail_key(
        &mut self,
        key: KeyEvent,
        card_id: String,
        scroll: usize,
    ) -> KanbanKeyResult {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.set_detail_scroll(card_id, scroll.saturating_sub(1));
                KanbanKeyResult::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.set_detail_scroll(card_id, scroll.saturating_add(1));
                KanbanKeyResult::Handled
            }
            KeyCode::PageUp => {
                self.set_detail_scroll(card_id, scroll.saturating_sub(10));
                KanbanKeyResult::Handled
            }
            KeyCode::PageDown => {
                self.set_detail_scroll(card_id, scroll.saturating_add(10));
                KanbanKeyResult::Handled
            }
            KeyCode::Char('m') => self.request_merge_for_detail(&card_id),
            KeyCode::Char('r') => KanbanKeyResult::Action(KanbanAction::Refresh),
            KeyCode::Esc | KeyCode::Char('q') => {
                self.view = KanbanView::Board;
                KanbanKeyResult::Handled
            }
            // 详情视图里 `Tab` 不切标签页。
            _ => KanbanKeyResult::Handled,
        }
    }

    fn set_detail_scroll(&mut self, card_id: String, scroll: usize) {
        self.view = KanbanView::Detail { card_id, scroll };
    }

    // ---- 状态变更 ----

    fn toggle_switch(&mut self) -> KanbanKeyResult {
        match &self.snapshot {
            Some(snapshot) => KanbanKeyResult::Action(KanbanAction::ToggleSwitch {
                target_enabled: !snapshot.switch_enabled,
            }),
            None => {
                self.status = Some("看板尚未加载，无法切换开关".to_string());
                KanbanKeyResult::Handled
            }
        }
    }

    /// `s`：仅在无看板 / 离线只读时可用。在线时按 `s` 无事发生，
    /// 以免重复启动一个已经在跑的看板。
    fn request_start(&mut self) -> KanbanKeyResult {
        let startable = matches!(
            self.snapshot.as_ref().map(|snapshot| &snapshot.mode),
            Some(BoardMode::EmptyNoBoard | BoardMode::OfflineReadOnly { .. })
        );
        if !startable {
            return KanbanKeyResult::Handled;
        }
        self.status = Some("正在启动当前项目看板...".to_string());
        KanbanKeyResult::Action(KanbanAction::StartProject)
    }

    /// `X`：仅在线时可用，且必须先确认。
    fn request_stop(&mut self) -> KanbanKeyResult {
        let online = matches!(
            self.snapshot.as_ref().map(|snapshot| &snapshot.mode),
            Some(BoardMode::Online)
        );
        if !online {
            return KanbanKeyResult::Handled;
        }
        self.confirm = Some(PendingConfirm::StopProject);
        KanbanKeyResult::Handled
    }

    fn request_merge_for_selection(&mut self) -> KanbanKeyResult {
        let Some((card_id, state)) = self
            .selected_card()
            .map(|card| (card.id.clone(), card.state.clone()))
        else {
            self.status = Some("当前列没有可操作的卡片".to_string());
            return KanbanKeyResult::Handled;
        };
        self.request_merge_for(&card_id, &state);
        KanbanKeyResult::Handled
    }

    fn request_merge_for_detail(&mut self, card_id: &str) -> KanbanKeyResult {
        let state = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.find_card(card_id))
            .map(|card| card.state.clone());
        match state {
            Some(state) => self.request_merge_for(card_id, &state),
            None => self.status = Some("卡片已不存在，无法合并".to_string()),
        }
        KanbanKeyResult::Handled
    }

    fn request_merge_for(&mut self, card_id: &str, state: &str) {
        match state {
            "awaiting_merge" => {
                self.confirm = Some(PendingConfirm::MergeRequest {
                    card_id: card_id.to_string(),
                });
            }
            "merge_queued" => {
                self.confirm = Some(PendingConfirm::MergeCancel {
                    card_id: card_id.to_string(),
                });
            }
            other => {
                self.status = Some(format!("当前状态不可合并（{other}）"));
            }
        }
    }

    fn request_recover(&mut self) -> KanbanKeyResult {
        // 可恢复坐标由 `KanbanBoardSnapshot::recoverable_merge_block` 统一判定，
        // 这样「能否按 R」与「横幅要不要提示按 R」共用同一个条件，不会走散。
        let target = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.recoverable_merge_block())
            .map(|(card_id, action_id)| (card_id.to_string(), action_id.to_string()));
        match target {
            Some((card_id, action_id)) => {
                self.confirm = Some(PendingConfirm::MergeRecover { card_id, action_id });
            }
            None => self.status = Some("当前没有可恢复的合并锁".to_string()),
        }
        KanbanKeyResult::Handled
    }

    fn move_column(&mut self, delta: isize) {
        let next = self.active_col as isize + delta;
        self.active_col = next.clamp(0, KanbanColumn::ALL.len() as isize - 1) as usize;
    }

    fn move_row(&mut self, delta: isize) {
        let len = self.column_len(self.active_col);
        if len == 0 {
            self.col_selected[self.active_col] = 0;
            return;
        }
        let current = self.col_selected[self.active_col].min(len - 1);
        self.col_selected[self.active_col] =
            (current as isize + delta).clamp(0, len as isize - 1) as usize;
    }

    fn column_len(&self, column: usize) -> usize {
        let Some(col) = KanbanColumn::ALL.get(column) else {
            return 0;
        };
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.cards_in(*col, self.show_all_done).len())
            .unwrap_or(0)
    }

    fn clamp_selections(&mut self) {
        for (index, column) in KanbanColumn::ALL.iter().enumerate() {
            let len = self
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.cards_in(*column, self.show_all_done).len())
                .unwrap_or(0);
            let max = len.saturating_sub(1);
            self.col_selected[index] = self.col_selected[index].min(max);
        }
        self.active_col = self.active_col.min(KanbanColumn::ALL.len() - 1);
    }

    fn selected_card(&self) -> Option<&KanbanCardView> {
        self.snapshot
            .as_ref()?
            .cards_in(*KanbanColumn::ALL.get(self.active_col)?, self.show_all_done)
            .get(self.col_selected.get(self.active_col).copied().unwrap_or(0))
            .copied()
    }

    fn selected_card_id(&self) -> Option<String> {
        self.selected_card().map(|card| card.id.clone())
    }

    /// 在新快照里按 id 找 `(列下标, 行下标)`。
    fn locate_card(&self, id: &str) -> Option<(usize, usize)> {
        let snapshot = self.snapshot.as_ref()?;
        for (index, column) in KanbanColumn::ALL.iter().enumerate() {
            if let Some(row) = snapshot
                .cards_in(*column, self.show_all_done)
                .iter()
                .position(|card| card.id == id)
            {
                return Some((index, row));
            }
        }
        None
    }
}

// ---- 渲染 ----

/// 渲染看板弹窗。零 I/O，只读 `popup` 与 `theme`。
pub fn render_kanban_popup_with(
    f: &mut Frame<'_>,
    popup: &KanbanPopup,
    area: Rect,
    theme: TuiTheme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    f.render_widget(Clear, area);
    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(theme.fg_faint))
        .title("kanban (Tab 切页, q 关闭)")
        .style(Style::new().bg(theme.bg_raised));
    let inner = outer.inner(area);
    f.render_widget(outer, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let snapshot = popup.snapshot.as_ref();
    let mut warning_rows = 0u16;
    if let Some(snapshot) = snapshot {
        if snapshot.merge_block.is_some() {
            warning_rows += 1;
        }
        if snapshot.parse_warning.is_some() {
            warning_rows += 1;
        }
    }

    let mut constraints = vec![Constraint::Length(1)];
    if warning_rows > 0 {
        constraints.push(Constraint::Length(warning_rows));
    }
    constraints.push(Constraint::Min(5));
    constraints.push(Constraint::Length(1));
    let chunks = Layout::vertical(constraints).split(inner);

    // spec §4.2 的阈值按**弹窗外框**宽度判定，而不是去掉边框后的 inner。
    let wide = area.width >= WIDE_LAYOUT_MIN_WIDTH;

    let mut cursor = 0;
    render_header(f, popup, chunks[cursor], theme);
    cursor += 1;
    if warning_rows > 0 {
        render_warnings(f, snapshot, chunks[cursor], theme);
        cursor += 1;
    }
    render_body(f, popup, chunks[cursor], wide, theme);
    cursor += 1;
    render_footer(f, popup, chunks[cursor], theme);
}

fn render_header(f: &mut Frame<'_>, popup: &KanbanPopup, area: Rect, theme: TuiTheme) {
    let Some(snapshot) = popup.snapshot.as_ref() else {
        let label = if popup.loading {
            "[加载中]"
        } else {
            "[未初始化]"
        };
        let line = Line::from(vec![
            Span::styled(format!("{label} "), Style::new().fg(theme.accent)),
            Span::styled("看板尚未加载", Style::new().fg(theme.fg_muted)),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    };

    let (mode_label, mode_color, note) = match &snapshot.mode {
        BoardMode::Online => ("[在线]", theme.success, None),
        BoardMode::OfflineReadOnly { reason } => ("[只读离线]", theme.warn, Some(reason.clone())),
        BoardMode::EmptyNoBoard => (
            "[未初始化]",
            theme.fg_muted,
            Some("当前项目暂无看板记录（按 s 启动看板）".to_string()),
        ),
    };
    let switch_state = if snapshot.switch_enabled {
        "开"
    } else {
        "关"
    };
    let summary = format!(
        "开关: {switch_state} ({})   排队中 {}   进行中 {}   待处理 {}   已完成 {}",
        snapshot.switch_scope,
        snapshot.total_in(KanbanColumn::Queued),
        snapshot.total_in(KanbanColumn::Doing),
        snapshot.total_in(KanbanColumn::NeedDecision),
        snapshot.total_in(KanbanColumn::Done),
    );
    let mut spans = vec![Span::styled(
        format!("{mode_label} "),
        Style::new().fg(mode_color),
    )];
    // 开关与各列计数优先于离线原因：80 列终端上 `note` 往往长到把这两项挤
    // 出屏幕，而它们才是用户扫一眼就想看的信息。原因放最后，被截断也无妨。
    spans.push(Span::styled(summary, Style::new().fg(theme.fg_muted)));
    if let Some(note) = note {
        spans.push(Span::styled(
            format!("  {note}"),
            Style::new().fg(theme.fg_faint),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_warnings(
    f: &mut Frame<'_>,
    snapshot: Option<&KanbanBoardSnapshot>,
    area: Rect,
    theme: TuiTheme,
) {
    let Some(snapshot) = snapshot else {
        return;
    };
    let mut lines = Vec::new();
    if let Some(block) = snapshot.merge_block.as_ref() {
        // 是否可恢复由快照统一判定，和 `request_recover` 共用同一个条件：
        // 离线或缺 `card_id`/`action_id` 时提示按键只会得到「当前没有可恢复
        // 的合并锁」，那就别提示。
        let text = if let Some((card_id, _)) = snapshot.recoverable_merge_block() {
            format!(
                "合并锁: {} 卡住 - {}（按 R 恢复合并锁）",
                card_id, block.reason
            )
        } else {
            format!(
                "合并锁: 卡住 - {}（记录不完整或离线，无法恢复）",
                block.reason
            )
        };
        lines.push(Line::from(Span::styled(text, Style::new().fg(theme.warn))));
    }
    if let Some(warning) = snapshot.parse_warning.as_ref() {
        lines.push(Line::from(Span::styled(
            format!("看板解析告警: {warning}"),
            Style::new().fg(theme.danger),
        )));
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn render_body(f: &mut Frame<'_>, popup: &KanbanPopup, area: Rect, wide: bool, theme: TuiTheme) {
    match &popup.view {
        KanbanView::Board => render_board(f, popup, area, wide, theme),
        KanbanView::Detail { card_id, scroll } => {
            render_detail(f, popup, card_id, *scroll, area, theme)
        }
    }
}

fn render_board(f: &mut Frame<'_>, popup: &KanbanPopup, area: Rect, wide: bool, theme: TuiTheme) {
    let snapshot = popup.snapshot.as_ref();
    if wide {
        let columns = Layout::horizontal([Constraint::Ratio(1, 4); 4]).split(area);
        for (index, column) in KanbanColumn::ALL.iter().enumerate() {
            render_column(f, popup, snapshot, *column, index, columns[index], theme);
        }
    } else {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(5)]).split(area);
        render_column_tabs(f, popup, rows[0], theme);
        let index = popup.active_col;
        render_column(
            f,
            popup,
            snapshot,
            KanbanColumn::ALL[index],
            index,
            rows[1],
            theme,
        );
    }
}

fn render_column_tabs(f: &mut Frame<'_>, popup: &KanbanPopup, area: Rect, theme: TuiTheme) {
    let mut spans = Vec::new();
    for (index, column) in KanbanColumn::ALL.iter().enumerate() {
        let count = popup
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.total_in(*column))
            .unwrap_or(0);
        let style = if index == popup.active_col {
            Style::new()
                .fg(theme.sel_fg)
                .bg(theme.sel_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(theme.fg_muted)
        };
        spans.push(Span::styled(
            format!(" {} {} ", column.title(), count),
            style,
        ));
        spans.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_column(
    f: &mut Frame<'_>,
    popup: &KanbanPopup,
    snapshot: Option<&KanbanBoardSnapshot>,
    column: KanbanColumn,
    index: usize,
    area: Rect,
    theme: TuiTheme,
) {
    let active = index == popup.active_col;
    let count = snapshot
        .map(|snapshot| snapshot.total_in(column))
        .unwrap_or(0);
    let border_style = if active {
        Style::new().fg(theme.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(theme.fg_faint)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(format!("{} {}", column.title(), count))
        .style(Style::new().bg(theme.bg_raised));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let cards = snapshot
        .map(|snapshot| snapshot.cards_in(column, popup.show_all_done))
        .unwrap_or_default();
    let width = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    if cards.is_empty() {
        lines.push(Line::from(Span::styled(
            "(空)",
            Style::new().fg(theme.fg_faint),
        )));
    }
    for (row, card) in cards.iter().enumerate() {
        let selected = active && row == popup.col_selected[index];
        lines.push(card_line(card, selected, width, theme));
    }
    if let Some(snapshot) = snapshot
        && column == KanbanColumn::Done
    {
        let hidden = snapshot.hidden_done_count(popup.show_all_done);
        if hidden > 0 {
            lines.push(Line::from(Span::styled(
                format!("... 还有 {hidden} 张，按 a 展开"),
                Style::new().fg(theme.fg_faint),
            )));
        } else if popup.show_all_done && snapshot.total_in(KanbanColumn::Done) > 0 {
            // 展开后要能看出怎么收回，否则 `a` 的作用是单向的。
            lines.push(Line::from(Span::styled(
                "... 按 a 收起已完成",
                Style::new().fg(theme.fg_faint),
            )));
        }
    }

    // 仅活动列滚动，保证选中项可见。
    let height = inner.height as usize;
    let selected = popup.col_selected[index].min(cards.len().saturating_sub(1));
    let scroll = if active && height > 0 && cards.len() > height {
        selected.saturating_sub(height - 1)
    } else {
        0
    };
    let paragraph = Paragraph::new(lines)
        .style(Style::new().bg(theme.bg_raised))
        .scroll((scroll.min(u16::MAX as usize) as u16, 0));
    f.render_widget(paragraph, inner);
}

fn card_line(
    card: &KanbanCardView,
    selected: bool,
    width: usize,
    theme: TuiTheme,
) -> Line<'static> {
    let (badge, badge_color) = card_badge(card, theme);
    // 下游角标紧跟在状态标记后：它回答「这张卡还卡着谁」，和状态是同一层信息。
    let downstream = downstream_badge(card, theme);
    let mut used = UnicodeWidthStr::width(badge.as_str());
    if let Some((text, _)) = downstream.as_ref() {
        used += UnicodeWidthStr::width(text.as_str()) + 1;
    }
    let available = width.saturating_sub(used + 1);
    let title = truncate_to_width(&card.title, available);
    let title_style = if selected {
        Style::new().fg(theme.sel_fg)
    } else {
        Style::new().fg(theme.fg)
    };
    let mut spans = vec![Span::styled(badge, Style::new().fg(badge_color))];
    if let Some((text, color)) = downstream {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(text, Style::new().fg(color)));
    }
    spans.push(Span::raw(" "));
    spans.push(Span::styled(title, title_style));
    let mut line = Line::from(spans);
    if selected {
        line = line.style(Style::new().bg(theme.sel_bg).add_modifier(Modifier::BOLD));
    }
    line
}

/// `queued` 卡的依赖子态（spec §4.3）。
///
/// - 没有被未满足的前置：返回 `None`，调用方维持原有的 `[排队]`——零视觉噪音；
/// - 全部未满足原因都是 `waiting`：`[等前置]`，中性色。那是正常排队，不是要人
///   介入的告警，否则「需处理」会被队列噪声淹没；
/// - 出现 `failed` / `cancelled` / `missing`：`[前置异常]`，红色。这张卡不会
///   自己开跑了，必须有人处理。
fn queued_badge(card: &KanbanCardView, theme: TuiTheme) -> Option<(String, ratatui::style::Color)> {
    if card.blocked_by.is_empty() {
        return None;
    }
    if card
        .blocked_by
        .iter()
        .all(|entry| entry.reason == "waiting")
    {
        return Some(("[等前置]".to_string(), theme.fg_muted));
    }
    Some(("[前置异常]".to_string(), theme.danger))
}

/// 未完成卡自带的未归档下游数量角标。`done` 卡不再阻塞任何人，不挂角标。
fn downstream_badge(
    card: &KanbanCardView,
    theme: TuiTheme,
) -> Option<(String, ratatui::style::Color)> {
    if card.state == "done" || card.dependents.is_empty() {
        return None;
    }
    Some((format!("[下游 {}]", card.dependents.len()), theme.fg_muted))
}

/// 卡片状态串 → 人话。依赖清单与下游清单共用，避免两处措辞漂移。
fn card_state_label(state: &str) -> &'static str {
    match state {
        "pre_queued" => "预排队",
        "queued" => "排队中",
        "running" => "进行中",
        "needs_you" => "待处理",
        "awaiting_merge" => "待合并",
        "merge_queued" => "合并中",
        "done" => "已完成",
        "failed" => "已失败",
        "cancelled" => "已取消",
        _ => "未知状态",
    }
}

/// 前置条目的状态文案：与桌面端 `dependencyStateLabel` 同一套说法。
///
/// 派生状态优先于卡片状态：已归档的 `Done` 前置卡要说「已满足」，被 `purge`
/// 掉的前置卡只能说「已删除」——它已经没有状态可读了。`waiting` 才回落到
/// 「它现在卡在哪一步」，那是人真正想知道的。
fn dependency_state_label(state: Option<&str>, status: &str) -> &'static str {
    match status {
        "satisfied" => "已满足",
        "failed" => "已失败",
        "cancelled" => "已取消",
        "missing" => "已删除",
        _ => state.map(card_state_label).unwrap_or("等待中"),
    }
}

fn card_badge(card: &KanbanCardView, theme: TuiTheme) -> (String, ratatui::style::Color) {
    if card.stale {
        return ("[失联]".to_string(), theme.warn);
    }
    if card.merging {
        return ("[合并中]".to_string(), theme.warn);
    }
    match card.state.as_str() {
        "pre_queued" => ("[预排队]".to_string(), theme.fg_muted),
        "queued" => match queued_badge(card, theme) {
            Some(badge) => badge,
            None => ("[排队]".to_string(), theme.fg_muted),
        },
        "running" => ("[进行中]".to_string(), theme.accent),
        "merge_queued" => match card.merge_queue_position {
            Some(position) => (format!("[合并#{position}]"), theme.warn),
            None => ("[合并中]".to_string(), theme.warn),
        },
        "awaiting_merge" => ("[待合并]".to_string(), theme.warn),
        "needs_you" => ("[需处理]".to_string(), theme.warn),
        "done" => ("[完成]".to_string(), theme.success),
        "failed" => ("[失败]".to_string(), theme.danger),
        "cancelled" => ("[已取消]".to_string(), theme.danger),
        other => (format!("[{other}]"), theme.fg_muted),
    }
}

fn render_detail(
    f: &mut Frame<'_>,
    popup: &KanbanPopup,
    card_id: &str,
    scroll: usize,
    area: Rect,
    theme: TuiTheme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(theme.fg_faint))
        .title(format!("卡片详情: {card_id}"))
        .style(Style::new().bg(theme.bg_raised));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let card = popup
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.find_card(card_id));
    let lines = match card {
        Some(card) => detail_lines(card, theme),
        None => vec![Line::from(Span::styled(
            "卡片已不存在（可能已归档），按 Esc 返回看板",
            Style::new().fg(theme.warn),
        ))],
    };
    let paragraph = Paragraph::new(lines)
        .style(Style::new().bg(theme.bg_raised))
        .wrap(Wrap { trim: false })
        .scroll((scroll.min(u16::MAX as usize) as u16, 0));
    f.render_widget(paragraph, inner);
}

fn detail_lines(card: &KanbanCardView, theme: TuiTheme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    // 值里可能带换行（例如失败原因），拆成多行，避免在详情页里只显示第一行或
    // 被右边界裁掉；首行带标签，后续行只显示内容。

    push_field(&mut lines, theme, "Card ID", card.id.clone());
    push_field(&mut lines, theme, "标题", card.title.clone());
    push_field(&mut lines, theme, "类型", card.kind.clone());
    push_field(&mut lines, theme, "状态", card.state.clone());
    push_field(&mut lines, theme, "列", card.column.title().to_string());
    if card.source_ref.is_some() || card.base_ref.is_some() {
        push_field(
            &mut lines,
            theme,
            "分支",
            format!(
                "{} -> {}",
                card.source_ref.as_deref().unwrap_or("-"),
                card.base_ref.as_deref().unwrap_or("-")
            ),
        );
    }
    push_field(
        &mut lines,
        theme,
        "Spec",
        card.spec_path.clone().unwrap_or_else(|| "-".to_string()),
    );
    push_field(
        &mut lines,
        theme,
        "Plan",
        card.plan_path.clone().unwrap_or_else(|| "-".to_string()),
    );
    push_field(
        &mut lines,
        theme,
        "Worktree",
        card.workdir.clone().unwrap_or_else(|| "-".to_string()),
    );
    push_field(
        &mut lines,
        theme,
        "Thread ID",
        card.thread_id.clone().unwrap_or_else(|| "-".to_string()),
    );
    push_field(
        &mut lines,
        theme,
        "Origin Thread ID",
        card.origin_thread_id
            .clone()
            .unwrap_or_else(|| "-".to_string()),
    );
    if let Some(origin) = card.origin_card.as_ref() {
        push_field(&mut lines, theme, "来源卡片", origin.clone());
    }
    if let Some(detail) = card.detail.as_ref() {
        push_field(&mut lines, theme, "详情", detail.clone());
    }
    if !card.dependency_items.is_empty() {
        // 段落标题自成一行：终端里没有折叠控件，标题必须一眼可扫。
        lines.push(Line::from(Span::styled(
            format!("前置依赖 ({})", card.dependency_items.len()),
            Style::new().fg(theme.fg_faint),
        )));
        for item in &card.dependency_items {
            // 归档只在「已满足」时不言自明地需要补一句：它已不在板面上。
            // `missing` 的状态文案本身就是「已删除」，不再重复标注。
            let archived_tag = item.archived.then_some("[已归档]");
            lines.push(dependency_line(
                item.id.as_str(),
                item.title.as_str(),
                dependency_state_label(item.state.as_deref(), item.status.as_str()),
                archived_tag,
                theme,
            ));
        }
    }
    if !card.dependents.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("下游卡片 ({})", card.dependents.len()),
            Style::new().fg(theme.fg_faint),
        )));
        for entry in &card.dependents {
            lines.push(dependency_line(
                entry.id.as_str(),
                entry.title.as_str(),
                card_state_label(entry.state.as_str()),
                None,
                theme,
            ));
        }
    }
    for (label, value) in [
        ("入队时间", &card.enqueued_at),
        ("完成时间", &card.terminal_at),
        ("合并排队", &card.merge_queued_at),
        ("观察时间", &card.observed_at),
        ("最后存活", &card.last_alive_at),
    ] {
        if let Some(value) = value {
            push_field(&mut lines, theme, label, value.clone());
        }
    }
    lines
}

/// 一条「标签: 值」行。值里的换行拆成多行，首行带标签，避免详情页只显示第一行
/// 或被右边界裁掉。
fn push_field(lines: &mut Vec<Line<'static>>, theme: TuiTheme, label: &'static str, value: String) {
    let mut segments = value.lines();
    match segments.next() {
        Some(first) => {
            lines.push(Line::from(vec![
                Span::styled(format!("{label}: "), Style::new().fg(theme.fg_faint)),
                Span::styled(first.to_string(), Style::new().fg(theme.fg)),
            ]));
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("{label}: "),
                Style::new().fg(theme.fg_faint),
            )));
        }
    }
    for segment in segments {
        lines.push(Line::from(Span::styled(
            segment.to_string(),
            Style::new().fg(theme.fg),
        )));
    }
}

/// 依赖清单里的一行：`ID · 标题 · 状态`，归档项追加一个静态标注。
///
/// 终端的行宽有限，所以不复刻桌面端的按钮与跳转，只把「它是谁、现在在哪」讲清。
fn dependency_line(
    id: &str,
    title: &str,
    state: &str,
    tag: Option<&'static str>,
    theme: TuiTheme,
) -> Line<'static> {
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(format!("{id} "), Style::new().fg(theme.fg_faint)),
        Span::styled(title.to_string(), Style::new().fg(theme.fg)),
        Span::styled(format!(" · {state}"), Style::new().fg(theme.fg_muted)),
    ];
    if let Some(tag) = tag {
        spans.push(Span::styled(
            format!(" {tag}"),
            Style::new().fg(theme.fg_faint),
        ));
    }
    Line::from(spans)
}

fn render_footer(f: &mut Frame<'_>, popup: &KanbanPopup, area: Rect, theme: TuiTheme) {
    let (text, color) = if let Some(confirm) = popup.confirm.as_ref() {
        let text = match confirm {
            PendingConfirm::MergeRequest { card_id } => {
                format!("确认请求合并 {card_id}？[y/n]")
            }
            PendingConfirm::MergeCancel { card_id } => {
                format!("确认取消合并 {card_id}？[y/n]")
            }
            PendingConfirm::MergeRecover { card_id, .. } => {
                format!("确认恢复合并锁 {card_id}？[y=done / 1=done / 2=needs_you / n=取消]")
            }
            PendingConfirm::StopProject => "确认停止当前项目看板？(保留历史数据) [y/N]".to_string(),
        };
        (text, theme.warn)
    } else if let Some(status) = popup.status.as_ref() {
        (status.clone(), theme.fg)
    } else if popup.is_detail_open() {
        (
            "↑/↓ 滚动  PgUp/PgDn 翻页  m 合并  r 刷新  Esc 返回看板".to_string(),
            theme.fg_faint,
        )
    } else {
        let hint = match popup.snapshot.as_ref().map(|snapshot| &snapshot.mode) {
            Some(BoardMode::Online) => {
                // `R` only works when the snapshot carries a recoverable merge
                // block; advertising it unconditionally would send the user to
                // a "当前没有可恢复的合并锁" dead end.
                let recover = popup
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.recoverable_merge_block())
                    .map(|_| "  R 恢复合并锁")
                    .unwrap_or_default();
                let hint = format!(
                    "←/→ 切列  ↑/↓ 选择  Enter 详情  m 合并{recover}  t 开关  a 展开/收起已完成  X 停止看板  r 刷新  Tab 切页  q 关闭"
                );
                (hint, theme.fg_faint)
            }
            Some(BoardMode::EmptyNoBoard | BoardMode::OfflineReadOnly { .. }) => (
                "←/→ 切列  ↑/↓ 选择  Enter 详情  s 启动看板  r 刷新  Tab 切页  q 关闭".to_string(),
                theme.fg_faint,
            ),
            None => (
                "←/→ 切列  ↑/↓ 选择  Enter 详情  r 刷新  Tab 切页  q 关闭".to_string(),
                theme.fg_faint,
            ),
        };
        hint
    };
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(text, Style::new().fg(color)))),
        area,
    );
}

/// 按显示宽度截断，超出时用省略号收尾。
fn truncate_to_width(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= width {
        return text.to_string();
    }
    let budget = width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + ch_width > budget {
            break;
        }
        out.push(ch);
        used += ch_width;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::kanban_client::{
        BlockedByEntryView, DependencyItemView, DependentEntryView, MergeBlockInfo,
    };

    fn card(id: &str, title: &str, state: &str) -> KanbanCardView {
        KanbanCardView {
            id: id.to_string(),
            title: title.to_string(),
            state: state.to_string(),
            column: KanbanColumn::from_state(state),
            kind: "implementation".to_string(),
            spec_path: None,
            plan_path: None,
            workdir: None,
            thread_id: None,
            origin_thread_id: None,
            source_ref: None,
            base_ref: None,
            origin_card: None,
            detail: None,
            enqueued_at: None,
            terminal_at: None,
            merge_queued_at: None,
            observed_at: None,
            last_alive_at: None,
            stale: false,
            merging: false,
            merge_queue_position: None,
            depends_on: Vec::new(),
            dependency_items: Vec::new(),
            blocked_by: Vec::new(),
            dependents: Vec::new(),
        }
    }

    fn snapshot(
        mode: BoardMode,
        cards: Vec<KanbanCardView>,
        merge_block: Option<MergeBlockInfo>,
    ) -> KanbanBoardSnapshot {
        KanbanBoardSnapshot {
            mode,
            switch_enabled: true,
            switch_scope: "project".to_string(),
            cards,
            merge_block,
            parse_warning: None,
        }
    }

    fn popup_with(
        cards: Vec<KanbanCardView>,
        mode: BoardMode,
        merge_block: Option<MergeBlockInfo>,
    ) -> KanbanPopup {
        let mut popup = KanbanPopup::new_loading();
        popup.apply_snapshot(snapshot(mode, cards, merge_block));
        popup
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// 读取缓冲区文本。宽字符（CJK）占两格，第二格是续位，必须按显示宽度
    /// 前进，否则每帧都会被续位空格切断成「排 队 中」。
    fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            let mut x = 0;
            while x < buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                out.push_str(symbol);
                x += UnicodeWidthStr::width(symbol).max(1) as u16;
            }
            out.push('\n');
        }
        out
    }

    fn render(popup: &KanbanPopup, width: u16, height: u16) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        terminal
            .draw(|f| {
                let area = f.area();
                render_kanban_popup_with(f, popup, area, TuiTheme::DARK);
            })
            .expect("draw kanban popup");
        buffer_text(terminal.backend().buffer())
    }

    fn selected_id(popup: &KanbanPopup) -> Option<String> {
        let snapshot = popup.snapshot.as_ref()?;
        let col = KanbanColumn::ALL[popup.active_col];
        snapshot
            .cards_in(col, popup.show_all_done)
            .get(popup.col_selected[popup.active_col])
            .map(|card| card.id.clone())
    }

    #[test]
    fn wide_layout_renders_four_columns_and_status_bar() {
        let popup = popup_with(
            vec![
                card("q1", "Queued task", "queued"),
                card("d1", "Doing task", "running"),
                card("n1", "Need task", "needs_you"),
                card("e1", "Done task", "done"),
            ],
            BoardMode::Online,
            None,
        );

        let text = render(&popup, 120, 30);
        for needle in [
            "排队中",
            "进行中",
            "待处理",
            "已完成",
            "[在线]",
            "Queued task",
            "Doing task",
            "Need task",
            "Done task",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }
    }

    #[test]
    fn narrow_layout_renders_single_active_column_and_switches_on_arrows() {
        let cards = vec![
            card("q1", "Queued only", "queued"),
            card("d1", "Doing only", "running"),
        ];

        let mut popup = popup_with(cards.clone(), BoardMode::Online, None);
        let text = render(&popup, 80, 24);
        assert!(text.contains("Queued only"), "initial column:\n{text}");
        assert!(!text.contains("Doing only"), "only one column:\n{text}");

        assert_eq!(
            popup.handle_key(key(KeyCode::Right)),
            KanbanKeyResult::Handled
        );
        let text = render(&popup, 80, 24);
        assert!(text.contains("Doing only"), "after right arrow:\n{text}");
        assert!(!text.contains("Queued only"), "column switched:\n{text}");

        let mut popup = popup_with(cards, BoardMode::Online, None);
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('l'))),
            KanbanKeyResult::Handled
        );
        let text = render(&popup, 80, 24);
        assert!(text.contains("Doing only"), "after l:\n{text}");
    }

    #[test]
    fn wide_layout_threshold_is_measured_on_outer_popup_width() {
        // spec §4.2：>= 100 走 4 列并排，< 100 走窄版列标签条。阈值必须按弹窗
        // 外框判定：100 的弹窗 inner 只有 98 宽，若按 inner 判定会错误降级。
        let cards = vec![
            card("q1", "Queued task", "queued"),
            card("d1", "Doing task", "running"),
            card("n1", "Need task", "needs_you"),
            card("e1", "Done task", "done"),
        ];

        let popup = popup_with(cards.clone(), BoardMode::Online, None);
        let wide = render(&popup, 100, 30);
        for needle in ["Queued task", "Doing task", "Need task", "Done task"] {
            assert!(
                wide.contains(needle),
                "width 100 should render all four columns, missing {needle:?}:\n{wide}"
            );
        }

        let narrow = render(&popup, 99, 30);
        assert!(
            narrow.contains("Queued task"),
            "width 99 active col:\n{narrow}"
        );
        for needle in ["Doing task", "Need task", "Done task"] {
            assert!(
                !narrow.contains(needle),
                "width 99 should render only the active column, found {needle:?}:\n{narrow}"
            );
        }
        // 窄版仍有列标签条。
        for needle in ["排队中", "进行中", "待处理", "已完成"] {
            assert!(
                narrow.contains(needle),
                "width 99 tab strip missing {needle:?}:\n{narrow}"
            );
        }
    }

    #[test]
    fn board_navigation_and_detail_view_roundtrip() {
        let mut second = card("q2", "Second task", "queued");
        second.spec_path = Some("/proj/q2.spec.md".to_string());
        second.workdir = Some("/proj/wt-q2".to_string());
        second.detail = Some("等待人工确认".to_string());

        let mut popup = popup_with(
            vec![card("q1", "First task", "queued"), second],
            BoardMode::Online,
            None,
        );

        popup.handle_key(key(KeyCode::Down));
        assert_eq!(popup.col_selected[0], 1);
        assert_eq!(selected_id(&popup).as_deref(), Some("q2"));

        popup.handle_key(key(KeyCode::Enter));
        assert!(popup.is_detail_open());

        let text = render(&popup, 120, 30);
        for needle in ["/proj/q2.spec.md", "/proj/wt-q2", "等待人工确认"] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }

        popup.handle_key(key(KeyCode::Char('j')));
        assert!(
            matches!(popup.view, KanbanView::Detail { scroll: 1, .. }),
            "j must scroll detail down: {:?}",
            popup.view
        );
        popup.handle_key(key(KeyCode::Char('k')));
        assert!(
            matches!(popup.view, KanbanView::Detail { scroll: 0, .. }),
            "k must scroll detail back up: {:?}",
            popup.view
        );

        assert_eq!(
            popup.handle_key(key(KeyCode::Esc)),
            KanbanKeyResult::Handled
        );
        assert!(!popup.is_detail_open());
        assert_eq!(popup.handle_key(key(KeyCode::Esc)), KanbanKeyResult::Close);
    }

    #[test]
    fn merge_confirm_flow_for_awaiting_merge_and_merge_queued() {
        let mut popup = popup_with(
            vec![
                card("q1", "Queued card", "queued"),
                card("aw", "Awaiting merge card", "awaiting_merge"),
                card("dq", "Merge queued card", "merge_queued"),
            ],
            BoardMode::Online,
            None,
        );

        // 待处理列：awaiting_merge。用 → 逐列过去，顺带覆盖列切换。
        popup.handle_key(key(KeyCode::Right));
        popup.handle_key(key(KeyCode::Right));
        popup.handle_key(key(KeyCode::Char('m')));
        assert!(matches!(
            &popup.confirm,
            Some(PendingConfirm::MergeRequest { card_id }) if card_id == "aw"
        ));
        popup.handle_key(key(KeyCode::Char('n')));
        assert!(popup.confirm.is_none());

        popup.handle_key(key(KeyCode::Char('m')));
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('y'))),
            KanbanKeyResult::Action(KanbanAction::MergeRequest {
                card_id: "aw".to_string()
            })
        );
        assert!(popup.confirm.is_none());

        // 进行中列：merge_queued -> 取消确认。
        popup.handle_key(key(KeyCode::Left));
        popup.handle_key(key(KeyCode::Char('m')));
        assert!(matches!(
            &popup.confirm,
            Some(PendingConfirm::MergeCancel { card_id }) if card_id == "dq"
        ));
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('y'))),
            KanbanKeyResult::Action(KanbanAction::MergeCancel {
                card_id: "dq".to_string()
            })
        );

        // 排队中列：queued 不弹确认，只在底栏提示不可合并。
        popup.handle_key(key(KeyCode::Left));
        popup.handle_key(key(KeyCode::Char('m')));
        assert!(popup.confirm.is_none());
        let text = render(&popup, 120, 30);
        assert!(text.contains("不可合并"), "footer:\n{text}");
    }

    #[test]
    fn merge_recover_confirm_flow_with_target_state() {
        let merge_block = MergeBlockInfo {
            card_id: "c9".to_string(),
            action_id: Some("act-9".to_string()),
            reason: "合并结果不确定".to_string(),
            phase: Some("uncertain".to_string()),
        };
        let mut popup = popup_with(
            vec![card("c9", "Stuck card", "done")],
            BoardMode::Online,
            Some(merge_block),
        );

        popup.handle_key(key(KeyCode::Char('R')));
        assert!(matches!(
            &popup.confirm,
            Some(PendingConfirm::MergeRecover { card_id, .. }) if card_id == "c9"
        ));
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('1'))),
            KanbanKeyResult::Action(KanbanAction::MergeRecover {
                card_id: "c9".to_string(),
                action_id: "act-9".to_string(),
                target_state: Some("done".to_string()),
            })
        );

        popup.handle_key(key(KeyCode::Char('R')));
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('2'))),
            KanbanKeyResult::Action(KanbanAction::MergeRecover {
                card_id: "c9".to_string(),
                action_id: "act-9".to_string(),
                target_state: Some("needs_you".to_string()),
            })
        );

        popup.handle_key(key(KeyCode::Char('R')));
        assert_eq!(
            popup.handle_key(key(KeyCode::Esc)),
            KanbanKeyResult::Handled
        );
        assert!(popup.confirm.is_none());
    }

    #[test]
    fn toggle_done_expansion_with_a_key() {
        let cards: Vec<KanbanCardView> = (1..=12)
            .map(|n| card(&format!("done-{n:02}"), &format!("done-{n:02}"), "done"))
            .collect();
        let mut popup = popup_with(cards, BoardMode::Online, None);

        let text = render(&popup, 120, 30);
        assert!(text.contains("还有 2 张"), "collapsed hint:\n{text}");
        assert!(!text.contains("done-11"), "11th card hidden:\n{text}");
        assert!(!text.contains("done-12"), "12th card hidden:\n{text}");

        assert_eq!(
            popup.handle_key(key(KeyCode::Char('a'))),
            KanbanKeyResult::Handled
        );
        let text = render(&popup, 120, 30);
        for n in 1..=12 {
            let title = format!("done-{n:02}");
            assert!(
                text.contains(&title),
                "missing {title} after expand:\n{text}"
            );
        }
        assert!(!text.contains("还有 2 张"));
        // 展开后必须给出收回的入口，否则 `a` 看起来是单向的。
        assert!(
            text.contains("按 a 收起"),
            "expanded Done column must advertise how to collapse:\n{text}"
        );

        // 再按一次 `a`：收起回 10 张。
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('a'))),
            KanbanKeyResult::Handled
        );
        let text = render(&popup, 120, 30);
        assert!(text.contains("还有 2 张"), "re-collapsed:\n{text}");
        assert!(!text.contains("done-12"), "12th hidden again:\n{text}");

        // 空 Done 列不该出现「收起」提示。
        let mut empty = popup_with(Vec::new(), BoardMode::Online, None);
        empty.handle_key(key(KeyCode::Char('a')));
        let text = render(&empty, 120, 30);
        assert!(
            !text.contains("按 a 收起"),
            "an empty Done column must not advertise collapsing:\n{text}"
        );
    }

    /// 记录不完整（缺 `card_id` / `action_id`）的合并锁不可恢复：不能提示
    /// 用户按 R ——那只会得到「当前没有可恢复的合并锁」。
    #[test]
    fn unrecoverable_merge_block_does_not_advertise_recovery() {
        let block = crate::tui::kanban_client::MergeBlockInfo {
            card_id: String::new(),
            action_id: None,
            reason: "记录损坏".to_string(),
            phase: None,
        };
        let popup = popup_with(
            vec![card("c1", "Card", "done")],
            BoardMode::Online,
            Some(block),
        );

        let text = render(&popup, 120, 30);
        assert!(text.contains("记录不完整"), "banner:\n{text}");
        assert!(
            !text.contains("按 R"),
            "an unrecoverable block must not advertise the R key:\n{text}"
        );

        // 按 R 也确认不了：底栏给出明确的解释，而不是静默无响应。
        let mut popup = popup;
        popup.handle_key(key(KeyCode::Char('R')));
        assert!(popup.confirm.is_none());
        assert_eq!(popup.status(), Some("当前没有可恢复的合并锁"));
    }

    /// 离线模式下即使记录完整也不能恢复（`request_recover` 要求在线），
    /// 所以横幅同样不该提示按 R。
    #[test]
    fn offline_merge_block_does_not_advertise_recovery() {
        let block = crate::tui::kanban_client::MergeBlockInfo {
            card_id: "c9".to_string(),
            action_id: Some("act-9".to_string()),
            reason: "合并结果不确定".to_string(),
            phase: Some("uncertain".to_string()),
        };
        let popup = popup_with(
            vec![card("c9", "Stuck card", "done")],
            BoardMode::OfflineReadOnly {
                reason: "看板服务未连接".to_string(),
            },
            Some(block),
        );

        let text = render(&popup, 120, 30);
        assert!(text.contains("无法恢复"), "banner:\n{text}");
        assert!(
            !text.contains("按 R"),
            "offline mode must not advertise the R key:\n{text}"
        );
    }

    #[test]
    fn apply_snapshot_preserves_selected_card_id_across_column_move_and_clamps_on_removal() {
        let mut popup = popup_with(
            vec![
                card("c1", "Moving card", "queued"),
                card("q2", "Stable queued", "queued"),
            ],
            BoardMode::Online,
            None,
        );
        assert_eq!(selected_id(&popup).as_deref(), Some("c1"));

        // c1 从 Queued 移到 Doing：焦点跟随过去。Doing 里另有一张卡排在 c1 前面，
        // 使选中下标为 1，后续删除才能真正走到钳位分支。
        popup.apply_snapshot(snapshot(
            BoardMode::Online,
            vec![
                card("d2", "Other doing", "running"),
                card("c1", "Moving card", "running"),
                card("q2", "Stable queued", "queued"),
                card("d3", "Third doing", "running"),
            ],
            None,
        ));
        assert_eq!(popup.active_col, 1);
        assert_eq!(popup.col_selected[1], 1);
        assert_eq!(selected_id(&popup).as_deref(), Some("c1"));

        // c1 消失：停在当前列，索引从 1 钳位到 0。
        popup.apply_snapshot(snapshot(
            BoardMode::Online,
            vec![
                card("q2", "Stable queued", "queued"),
                card("d2", "Other doing", "running"),
            ],
            None,
        ));
        assert_eq!(popup.active_col, 1);
        assert_eq!(popup.col_selected[1], 0);

        // 当前列变空也不 panic。
        popup.apply_snapshot(snapshot(
            BoardMode::Online,
            vec![card("q2", "Stable queued", "queued")],
            None,
        ));
        assert_eq!(popup.active_col, 1);
        assert_eq!(popup.col_selected[1], 0);
        let _ = render(&popup, 120, 30);
    }

    #[test]
    fn tab_in_board_returns_switch_tab_and_in_detail_is_ignored() {
        let mut popup = popup_with(
            vec![card("q1", "Only card", "queued")],
            BoardMode::Online,
            None,
        );

        assert_eq!(
            popup.handle_key(key(KeyCode::Tab)),
            KanbanKeyResult::SwitchTab
        );

        popup.handle_key(key(KeyCode::Enter));
        assert!(popup.is_detail_open());
        assert_eq!(
            popup.handle_key(key(KeyCode::Tab)),
            KanbanKeyResult::Handled
        );
        assert!(popup.is_detail_open());
    }

    #[test]
    fn transient_status_is_cleared_on_next_key_press() {
        let mut popup = popup_with(
            vec![
                card("q1", "Queued card", "queued"),
                card("d1", "Doing card", "running"),
            ],
            BoardMode::Online,
            None,
        );

        // `queued` 不可合并：底栏应写入临时提示。
        popup.handle_key(key(KeyCode::Char('m')));
        assert_eq!(popup.status.as_deref(), Some("当前状态不可合并（queued）"));

        // 下一次无关按键先清空旧提示，随后处理器写入的新提示生效（先清后写）。
        popup.handle_key(key(KeyCode::Right));
        assert!(popup.status.is_none(), "status should clear on next key");
        popup.handle_key(key(KeyCode::Char('m')));
        assert_eq!(popup.status.as_deref(), Some("当前状态不可合并（running）"));

        // 详情视图同样清空。
        popup.handle_key(key(KeyCode::Enter));
        assert!(popup.is_detail_open());
        assert!(popup.status.is_none());
        popup.handle_key(key(KeyCode::Down));
        assert!(popup.status.is_none());
    }

    #[test]
    fn detail_renders_multiline_detail_field() {
        let mut card = card("q1", "Multi detail", "queued");
        card.detail = Some("第一行\n第二行".to_string());
        let mut popup = popup_with(vec![card], BoardMode::Online, None);

        popup.handle_key(key(KeyCode::Enter));
        assert!(popup.is_detail_open());

        let text = render(&popup, 120, 30);
        assert!(text.contains("第一行"), "first line:\n{text}");
        assert!(text.contains("第二行"), "second line:\n{text}");
    }

    // -- 依赖展示（spec §4.3） --------------------------------------------

    fn dep_item(
        id: &str,
        title: &str,
        state: Option<&str>,
        archived: bool,
        status: &str,
    ) -> DependencyItemView {
        DependencyItemView {
            id: id.to_string(),
            title: title.to_string(),
            state: state.map(str::to_string),
            archived,
            status: status.to_string(),
        }
    }

    fn blocked(id: &str, title: &str, state: Option<&str>, reason: &str) -> BlockedByEntryView {
        BlockedByEntryView {
            id: id.to_string(),
            title: title.to_string(),
            state: state.map(str::to_string),
            reason: reason.to_string(),
        }
    }

    fn dependent(id: &str, title: &str, state: &str) -> DependentEntryView {
        DependentEntryView {
            id: id.to_string(),
            title: title.to_string(),
            state: state.to_string(),
        }
    }

    /// 只有全部未满足原因都是正常等待时才是 `[等前置]`（中性色）。
    /// 没有任何未满足依赖的卡完全不挂新标记，与改版前逐字一致。
    #[test]
    fn board_list_marks_waiting_and_abnormal_dependencies() {
        let mut waiting = card("w1", "Wait card", "queued");
        waiting.blocked_by = vec![
            blocked("a", "A", Some("running"), "waiting"),
            blocked("b", "B", Some("awaiting_merge"), "waiting"),
        ];
        let mut abnormal = card("x1", "Abnormal card", "queued");
        abnormal.blocked_by = vec![
            blocked("a", "A", Some("failed"), "failed"),
            blocked("b", "B", Some("running"), "waiting"),
        ];
        let plain = card("q1", "Plain card", "queued");

        let popup = popup_with(vec![waiting, abnormal, plain], BoardMode::Online, None);
        let text = render(&popup, 120, 30);

        assert_eq!(
            card_badge(
                popup.snapshot.as_ref().unwrap().find_card("w1").unwrap(),
                TuiTheme::DARK
            ),
            ("[等前置]".to_string(), TuiTheme::DARK.fg_muted),
            "normal waiting must stay neutral"
        );
        assert_eq!(
            card_badge(
                popup.snapshot.as_ref().unwrap().find_card("x1").unwrap(),
                TuiTheme::DARK
            ),
            ("[前置异常]".to_string(), TuiTheme::DARK.danger),
        );
        assert_eq!(
            card_badge(
                popup.snapshot.as_ref().unwrap().find_card("q1").unwrap(),
                TuiTheme::DARK
            ),
            ("[排队]".to_string(), TuiTheme::DARK.fg_muted),
            "a card with no unmet dependency renders exactly as before"
        );
        assert!(text.contains("[等前置]"), "{text}");
        assert!(text.contains("[前置异常]"), "{text}");
    }

    /// 标记只看「未满足」，不看状态串之外的东西：非 `queued` 卡即使脏数据里带
    /// 着 `blocked_by` 也不挂标记（生产快照里它们的 `blocked_by` 就是空的）。
    #[test]
    fn dependency_markers_require_queued_state() {
        let mut running = card("r1", "Running card", "running");
        running.blocked_by = vec![blocked("a", "A", Some("failed"), "failed")];
        assert_eq!(card_badge(&running, TuiTheme::DARK).0, "[进行中]");

        let mut merging = card("m1", "Merging card", "running");
        merging.merging = true;
        merging.blocked_by = vec![blocked("a", "A", Some("running"), "waiting")];
        assert_eq!(card_badge(&merging, TuiTheme::DARK).0, "[合并中]");

        // stale 优先级同样高于依赖标记。
        let mut stale = card("s1", "Stale card", "queued");
        stale.stale = true;
        stale.blocked_by = vec![blocked("a", "A", Some("running"), "waiting")];
        assert_eq!(card_badge(&stale, TuiTheme::DARK).0, "[失联]");
    }

    /// 未完成卡自带未归档下游时标注数量；`done` 卡不再阻塞任何人，不标注。
    #[test]
    fn board_list_marks_downstream_count_on_unfinished_cards() {
        let mut upstream = card("u1", "Upstream", "running");
        upstream.dependents = vec![
            dependent("d1", "Down one", "queued"),
            dependent("d2", "Down two", "queued"),
        ];
        let mut done = card("e1", "Finished", "done");
        done.dependents = vec![dependent("d3", "Down three", "queued")];

        let popup = popup_with(vec![upstream, done], BoardMode::Online, None);
        let text = render(&popup, 120, 30);
        assert!(text.contains("[下游 2]"), "upstream count:\n{text}");
        assert!(
            !text.contains("[下游 1]"),
            "done card must not mark:\n{text}"
        );
    }

    /// 详情页两组段落：逐行 ID / 标题 / 状态，归档与删除各自标注。
    #[test]
    fn detail_renders_upstream_and_downstream_sections() {
        let mut target = card("target", "Target card", "queued");
        target.depends_on = vec!["dep-a".into(), "dep-b".into(), "dep-gone".into()];
        target.dependency_items = vec![
            dep_item("dep-a", "前置 A", Some("running"), false, "waiting"),
            dep_item("dep-b", "前置 B", Some("done"), true, "satisfied"),
            dep_item("dep-gone", "dep-gone", None, false, "missing"),
        ];
        target.blocked_by = vec![blocked("dep-a", "前置 A", Some("running"), "waiting")];
        target.dependents = vec![dependent("down-1", "下游一", "queued")];

        let mut popup = popup_with(vec![target], BoardMode::Online, None);
        popup.handle_key(key(KeyCode::Enter));
        assert!(popup.is_detail_open());
        let text = render(&popup, 120, 40);

        for needle in [
            "前置依赖 (3)",
            "dep-a",
            "前置 A",
            "进行中",
            "dep-b",
            "已归档",
            "dep-gone",
            "已删除",
            "下游卡片 (1)",
            "down-1",
            "下游一",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }
    }

    /// 没有依赖关系时详情页不多出任何段落标题：老 daemon 的快照与改版前一致。
    #[test]
    fn detail_without_dependencies_adds_no_sections() {
        let mut popup = popup_with(
            vec![card("q1", "Plain card", "queued")],
            BoardMode::Online,
            None,
        );
        popup.handle_key(key(KeyCode::Enter));
        let text = render(&popup, 120, 40);
        assert!(!text.contains("前置依赖"), "{text}");
        assert!(!text.contains("下游卡片"), "{text}");
    }

    #[test]
    fn s_key_triggers_start_project_when_empty_or_offline() {
        // 无看板：`s` 应请求启动，并给出进程内反馈。
        let mut empty = popup_with(Vec::new(), BoardMode::EmptyNoBoard, None);
        assert_eq!(
            empty.handle_key(key(KeyCode::Char('s'))),
            KanbanKeyResult::Action(KanbanAction::StartProject)
        );
        assert_eq!(empty.status.as_deref(), Some("正在启动当前项目看板..."));

        // 离线只读：同样允许启动（用户此时正需要把看板拉起来）。
        let mut offline = popup_with(
            Vec::new(),
            BoardMode::OfflineReadOnly {
                reason: "socket 不可达".to_string(),
            },
            None,
        );
        assert_eq!(
            offline.handle_key(key(KeyCode::Char('s'))),
            KanbanKeyResult::Action(KanbanAction::StartProject)
        );

        // 在线时 `s` 不是启动键：应当什么都不做，避免重复启动。
        let mut online = popup_with(vec![], BoardMode::Online, None);
        assert_eq!(
            online.handle_key(key(KeyCode::Char('s'))),
            KanbanKeyResult::Handled
        );
    }

    #[test]
    fn shift_x_confirms_before_stopping_online_kanban() {
        let mut popup = popup_with(vec![], BoardMode::Online, None);

        // 第一下 `X` 只进入确认态，不直接执行。
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('X'))),
            KanbanKeyResult::Handled
        );
        let text = render(&popup, 120, 30);
        assert!(
            text.contains("确认停止当前项目看板？(保留历史数据) [y/N]"),
            "confirm prompt:\n{text}"
        );

        // `n` 取消：不产生动作。
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('n'))),
            KanbanKeyResult::Handled
        );
        assert!(popup.confirm.is_none(), "`n` must clear the confirm state");
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('X'))),
            KanbanKeyResult::Handled
        );

        // 回车也取消：`[y/N]` 里的大写 `N` 承诺「默认不」。
        assert_eq!(
            popup.handle_key(key(KeyCode::Enter)),
            KanbanKeyResult::Handled
        );
        assert!(
            popup.confirm.is_none(),
            "Enter must cancel, not silently do nothing"
        );
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('X'))),
            KanbanKeyResult::Handled
        );

        // `y` 确认：返回停止意图并给出反馈。
        assert_eq!(
            popup.handle_key(key(KeyCode::Char('y'))),
            KanbanKeyResult::Action(KanbanAction::StopProject)
        );
        assert_eq!(popup.status.as_deref(), Some("正在停止当前项目看板..."));

        // 离线时 `X` 不生效。
        let mut offline = popup_with(Vec::new(), BoardMode::EmptyNoBoard, None);
        assert_eq!(
            offline.handle_key(key(KeyCode::Char('X'))),
            KanbanKeyResult::Handled
        );
    }

    #[test]
    fn footer_advertises_start_when_offline_and_stop_when_online() {
        let empty = popup_with(Vec::new(), BoardMode::EmptyNoBoard, None);
        let text = render(&empty, 120, 30);
        assert!(text.contains("s 启动看板"), "offline footer:\n{text}");
        // 空态提示本身也要指出启动入口——底部按键栏在窄屏会被截断,头部才是
        // 用户第一眼看到的那一行。
        assert!(
            text.contains("按 s 启动看板"),
            "empty-state note must point at the start key:\n{text}"
        );
        assert!(
            !text.contains("X 停止看板"),
            "offline must not advertise stop:\n{text}"
        );

        let online = popup_with(Vec::new(), BoardMode::Online, None);
        let text = render(&online, 120, 30);
        assert!(text.contains("X 停止看板"), "online footer:\n{text}");
        assert!(
            !text.contains("s 启动看板"),
            "online must not advertise start:\n{text}"
        );
    }

    /// The board footer line, identified by the column-switch hint it carries
    /// (the outer border title also mentions `q 关闭`).
    fn board_footer_line(text: &str) -> String {
        text.lines()
            .find(|line| line.contains("←/→ 切列"))
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn detail_footer_advertises_page_keys() {
        let mut popup = popup_with(vec![card("c1", "Card", "queued")], BoardMode::Online, None);
        popup.handle_key(key(KeyCode::Enter));
        assert!(popup.is_detail_open());
        let text = render(&popup, 120, 30);
        assert!(
            text.contains("PgUp/PgDn"),
            "the detail footer must advertise paging:\n{text}"
        );
    }

    #[test]
    fn online_board_footer_advertises_done_toggle_and_recovery() {
        let clean = popup_with(vec![card("c1", "Card", "queued")], BoardMode::Online, None);
        let footer = board_footer_line(&render(&clean, 120, 30));
        assert!(
            footer.contains("a 展开/收起已完成"),
            "online footer must advertise the done-collapse toggle: {footer}"
        );
        assert!(
            !footer.contains("R 恢复合并锁"),
            "no merge block means no recovery hint: {footer}"
        );

        // A complete online merge block is recoverable: the footer advertises
        // `R` just like the banner does.
        let block = MergeBlockInfo {
            card_id: "c9".to_string(),
            action_id: Some("act-9".to_string()),
            reason: "合并结果不确定".to_string(),
            phase: Some("uncertain".to_string()),
        };
        let stuck = popup_with(
            vec![card("c9", "Stuck card", "done")],
            BoardMode::Online,
            Some(block),
        );
        let footer = board_footer_line(&render(&stuck, 120, 30));
        assert!(
            footer.contains("R 恢复合并锁"),
            "a recoverable merge block advertises R in the footer: {footer}"
        );
    }

    #[test]
    fn loading_footer_drops_actions_that_need_a_snapshot() {
        let loading = KanbanPopup::new_loading();
        let footer = board_footer_line(&render(&loading, 120, 30));
        assert!(
            footer.contains("r 刷新"),
            "loading footer keeps refresh: {footer}"
        );
        assert!(
            !footer.contains("m 合并"),
            "loading must not advertise merge: {footer}"
        );
        assert!(
            !footer.contains("t 开关"),
            "loading must not advertise the switch toggle: {footer}"
        );
    }
}
