//! The subagent tab of the runtime popup: the current root's children, and a
//! detail level that later work fills with the child's live trace.
//!
//! This module owns only state and rendering. Fetching the child list needs a
//! socket, so the caller resolves it and hands the popup the result; that keeps
//! this file testable without a daemon.

use std::collections::HashSet;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
#[cfg(test)]
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

pub use super::subagent_tree::SubagentUsage;

use super::cell::{CallState, HistoryCell};
use super::history::{HistoryState, HistoryView};
use super::subagent_tree::{
    self, SubagentActivitySummary, SubagentTreeNode, TreeNodeSource, build_subagent_tree,
    format_role_badge, format_tokens_compact, short_task_id, state_color_for, subline_prefix,
    task_state_presentation, tree_prefix,
};
use super::theme::TuiTheme;
use super::wrap::truncate_to_width;
use yi_agent_core::subagent::SubagentRole;
use yi_agent_core::subagent::trace::TraceFact;

/// The persisted row kinds the daemon can report, and what a subscription asks
/// for when it wants everything.
pub const TRACE_FACT_KINDS: [&str; 4] =
    ["assistant_text", "tool_call", "tool_result", "state_note"];

/// One task in the root's subtree, as the daemon reported it.
///
/// Everything but `task_id`/`state`/`parent_task_id`/`active` is optional: an
/// old daemon omits the newer fields and they read as absent, and the row falls
/// back to the task id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentListItem {
    pub task_id: String,
    /// What the child is working on. Absent when the source only knows task
    /// identity and state, in which case the id is rendered instead.
    pub objective: Option<String>,
    pub state: String,
    /// The newest trace row's one-line summary. Live tasks only; the daemon
    /// omits it (and the mapping clears it) once the task is terminal.
    pub last_step: Option<String>,
    /// True while the child can still make progress; a finished child stays in
    /// the list but stops advertising a current step.
    pub active: bool,
    /// The task's parent. Lets the detail level show only the children of the
    /// task on screen, which is what makes drilling down a tree walk.
    pub parent_task_id: Option<String>,
    /// The specialization the task was routed to, shown as a `[Role]` badge.
    pub subagent_role: Option<SubagentRole>,
    /// The model the worker resolved, shown trailing the subline when present.
    pub model: Option<String>,
    /// Cumulative token usage, summed into the list header and each row.
    pub usage: SubagentUsage,
}

impl SubagentListItem {
    #[allow(dead_code)] // Read by the terminal-state presentation; tests assert it.
    pub fn is_finished(&self) -> bool {
        !self.active
    }
}

impl TreeNodeSource for SubagentListItem {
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

/// The list cursor and its view state.
///
/// The selection is tracked by `task_id`, not index, so a snapshot refresh that
/// inserts or reorders rows keeps the cursor on the task the user picked. The
/// other fields are presentation: which parents are collapsed, whether the
/// "only in progress" filter is on, and the top of the scroll window (maintained
/// for the mouse; rendering recomputes its own window so it stays pure).
#[derive(Debug, Clone)]
pub struct TraceListPopup {
    pub selected_task_id: Option<String>,
    pub scroll_top: usize,
    pub collapsed: HashSet<String>,
    pub active_only: bool,
}

impl TraceListPopup {
    pub fn new() -> Self {
        Self {
            selected_task_id: None,
            scroll_top: 0,
            collapsed: HashSet::new(),
            active_only: false,
        }
    }

    /// The flattened, visible tree for the current state.
    pub fn visible_nodes(&self, state: &SubagentListState) -> Vec<SubagentTreeNode> {
        build_subagent_tree(
            &state.items,
            state.root_task_id.as_deref(),
            &self.collapsed,
            self.active_only,
        )
    }

    /// Bring the cursor and filter in line with a fresh snapshot.
    ///
    /// Keeps the selected task selected if it is still visible. When it is not
    /// — a collapsed parent hid it, or the filter dropped it — the cursor climbs
    /// to the nearest *visible* ancestor, which is the row that now represents
    /// it (a collapsed parent stands in for its hidden subtree). Only when no
    /// ancestor is visible either does it fall back to the first row. When the
    /// "only in progress" filter is on and no task is active any more, the
    /// filter switches itself off: an empty list would otherwise read as
    /// "no agents" rather than "none running".
    pub fn reconcile(&mut self, state: &SubagentListState) {
        if self.active_only && state.active_count() == 0 {
            self.active_only = false;
        }
        let nodes = self.visible_nodes(state);
        if nodes.is_empty() {
            self.selected_task_id = None;
            self.scroll_top = 0;
            return;
        }
        let visible = |id: &str| nodes.iter().any(|node| node.task_id == id);
        if self.selected_task_id.as_deref().is_some_and(visible) {
            return;
        }
        let mut chosen = None;
        if let Some(mut id) = self.selected_task_id.clone() {
            // Walk up the parent chain until a still-visible ancestor appears.
            // `seen` guards against a malformed self/cyclic parent link.
            let mut seen = HashSet::new();
            while seen.insert(id.clone()) {
                let Some(parent) = state.get(&id).and_then(|item| item.parent_task_id.clone())
                else {
                    break;
                };
                if visible(&parent) {
                    chosen = Some(parent);
                    break;
                }
                id = parent;
            }
        }
        self.selected_task_id = Some(chosen.unwrap_or_else(|| nodes[0].task_id.clone()));
    }

    /// Index of the selected node within `nodes`, clamped into range.
    fn selected_index(&self, nodes: &[SubagentTreeNode]) -> usize {
        let Some(selected) = self.selected_task_id.as_deref() else {
            return 0;
        };
        nodes
            .iter()
            .position(|node| node.task_id == selected)
            .unwrap_or(0)
            .min(nodes.len().saturating_sub(1))
    }

    pub fn move_up(&mut self, state: &SubagentListState) {
        let nodes = self.visible_nodes(state);
        if nodes.is_empty() {
            return;
        }
        let index = self.selected_index(&nodes).saturating_sub(1);
        self.selected_task_id = Some(nodes[index].task_id.clone());
    }

    pub fn move_down(&mut self, state: &SubagentListState) {
        let nodes = self.visible_nodes(state);
        if nodes.is_empty() {
            return;
        }
        let index = (self.selected_index(&nodes) + 1).min(nodes.len() - 1);
        self.selected_task_id = Some(nodes[index].task_id.clone());
    }

    /// Toggle collapse on the selected node (no-op on a leaf).
    pub fn toggle_collapse(&mut self, state: &SubagentListState) {
        let nodes = self.visible_nodes(state);
        if nodes.is_empty() {
            return;
        }
        let node = &nodes[self.selected_index(&nodes)];
        if node.child_count == 0 {
            return;
        }
        let task_id = node.task_id.clone();
        if !self.collapsed.remove(&task_id) {
            self.collapsed.insert(task_id);
        }
    }

    /// Collapse the selected node.
    pub fn collapse_selected(&mut self, state: &SubagentListState) {
        let nodes = self.visible_nodes(state);
        if nodes.is_empty() {
            return;
        }
        let node = &nodes[self.selected_index(&nodes)];
        if node.child_count == 0 {
            return;
        }
        self.collapsed.insert(node.task_id.clone());
    }

    /// Expand the selected node.
    pub fn expand_selected(&mut self, state: &SubagentListState) {
        let nodes = self.visible_nodes(state);
        if nodes.is_empty() {
            return;
        }
        let node = &nodes[self.selected_index(&nodes)];
        self.collapsed.remove(&node.task_id);
    }

    /// Flip the "only in progress" filter, then re-clamp the cursor.
    pub fn toggle_active_only(&mut self, state: &SubagentListState) {
        self.active_only = !self.active_only;
        self.reconcile(state);
    }

    /// The id of the task under the cursor, if any.
    pub fn selected_id<'a>(&self, state: &'a SubagentListState) -> Option<&'a str> {
        let selected = self.selected_task_id.as_deref()?;
        let nodes = self.visible_nodes(state);
        if !nodes.iter().any(|node| node.task_id == selected) {
            return None;
        }
        // Borrow the id back out of `state` so the returned lifetime is the
        // caller's, not this popup's.
        state.get(selected).map(|item| item.task_id.as_str())
    }
}

impl Default for TraceListPopup {
    fn default() -> Self {
        Self::new()
    }
}

/// The kinds of pending decision the detail level can raise for the caller.
///
/// The popup owns no socket, so it records the intent and the event loop
/// performs it. `SendMessage` carries its text; `Cancel` is only ever raised
/// after the two-step cancel preview has been confirmed here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceAction {
    /// Queue a user message for the task.
    SendMessage { task_id: String, text: String },
    /// Cancel the task. `confirmation_token` is `None` on the first press,
    /// which asks the daemon for a preview, and `Some` on the confirming press,
    /// which is the only form the daemon treats as the actual cancel.
    Cancel {
        task_id: String,
        confirmation_token: Option<String>,
    },
}

/// The read-only trace of one task, rendered as history cells.
///
/// Rows arrive from the daemon already tagged by kind. The view folds them the
/// same way the main transcript folds `AgentEvent`s: a run of assistant text
/// becomes one growing message, and a tool call and its result are separate
/// cells so the tool's state is visible without expanding anything. The view
/// holds no subscription of its own; the caller feeds it rows.
#[derive(Debug, Default)]
pub struct TraceFeed {
    history: HistoryState,
    /// The id of the newest row folded in. A subscription resumes after it.
    high_water_id: i64,
}

impl TraceFeed {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn high_water_id(&self) -> i64 {
        self.high_water_id
    }

    pub fn history(&self) -> &HistoryState {
        &self.history
    }

    pub fn is_empty(&self) -> bool {
        self.history.cells.is_empty()
    }

    /// How many history cells the trace has folded into so far.
    pub fn row_count(&self) -> usize {
        self.history.cells.len()
    }

    /// Scroll with a sign convention of negative = up (increases the
    /// bottom-anchored offset) and positive = down, clamping the offset to what
    /// the trace actually has to show.
    ///
    /// `max_scroll_offset` measures the overflow in rendered lines, so an
    /// unclamped up-scroll would let the offset run past the top and force the
    /// user to press down many times before the view moved. Offsets are
    /// bottom-anchored (0 = bottom, larger = further up), matching
    /// `HistoryState::scroll_up`/`scroll_down`.
    pub fn scroll_clamped(&mut self, delta: isize, viewport_width: u16, viewport_height: u16) {
        let max = self
            .history
            .max_scroll_offset(viewport_width, viewport_height);
        if delta < 0 {
            self.history.scroll_offset = self
                .history
                .scroll_offset
                .saturating_add(delta.unsigned_abs())
                .min(max);
        } else {
            // Clamp before subtracting: `scroll_to_top` parks the offset at
            // `usize::MAX`, so an unclamped `saturating_sub` would leave the
            // view stuck far above the top and a single down-step invisible.
            self.history.scroll_offset = self
                .history
                .scroll_offset
                .min(max)
                .saturating_sub(delta as usize);
        }
    }

    pub fn scroll_to_top(&mut self) {
        self.history.scroll_offset = usize::MAX;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.history.scroll_offset = 0;
    }

    /// Fold one persisted row in, at the given width.
    ///
    /// A row that does not parse is dropped rather than aborting the view: a
    /// future writer may add a kind this build does not know, and losing one
    /// line beats losing the stream. The high-water mark only advances for
    /// rows that were accepted, so a dropped row is not skipped over silently
    /// if it later becomes parseable.
    pub fn push_row(&mut self, event_id: i64, kind: &str, payload_json: &str, width: u16) {
        if event_id > self.high_water_id {
            self.high_water_id = event_id;
        }
        let Some(fact) = parse_trace_fact(kind, payload_json) else {
            return;
        };
        self.push_fact(&fact, width);
    }

    /// Fold a decoded fact in, at the given width.
    pub fn push_fact(&mut self, fact: &TraceFact, width: u16) {
        match fact {
            TraceFact::AssistantText { text } => self.append_assistant_text(text, width),
            TraceFact::ToolCall { name, summary } => {
                self.history.push(tool_call_cell(name, summary), width);
            }
            TraceFact::ToolResult {
                name,
                is_error,
                summary,
            } => {
                // A result row closes the tool call it belongs to. The writer
                // persists call and result as separate rows, so the call cell
                // would otherwise stay "running" forever.
                self.history.resolve_running_tool_call(name, !*is_error);
                self.history
                    .push(tool_result_cell(name, *is_error, summary), width);
            }
            TraceFact::StateNote { note } => {
                self.history.push(
                    HistoryCell::Separator {
                        label: Some(format!("· {note}")),
                    },
                    width,
                );
            }
        }
    }

    /// Extend the trailing assistant message, or start one.
    ///
    /// The aggregator on the writer side releases whatever text it has when a
    /// tool boundary arrives, so a run of `assistant_text` rows is genuinely one
    /// message split by the flush threshold, not two messages. Folding them
    /// back into one cell is what makes the view read like the main transcript.
    fn append_assistant_text(&mut self, text: &str, width: u16) {
        if self.history.extend_last_assistant_text(text, width) {
            return;
        }
        self.history
            .push(HistoryCell::from_assistant_text(text), width);
    }
}

/// Decode a persisted trace row.
///
/// The payload is the fact's own serde encoding, so it decodes on its own; the
/// `kind` column is a cross-check. A row whose payload and column disagree is
/// treated as unparseable, which keeps a corrupted row from being rendered
/// under the wrong heading.
fn parse_trace_fact(kind: &str, payload_json: &str) -> Option<TraceFact> {
    let fact: TraceFact = serde_json::from_str(payload_json).ok()?;
    if trace_fact_kind(&fact) == kind {
        Some(fact)
    } else {
        None
    }
}

fn trace_fact_kind(fact: &TraceFact) -> &'static str {
    match fact {
        TraceFact::AssistantText { .. } => "assistant_text",
        TraceFact::ToolCall { .. } => "tool_call",
        TraceFact::ToolResult { .. } => "tool_result",
        TraceFact::StateNote { .. } => "state_note",
    }
}

fn tool_call_cell(name: &str, summary: &str) -> HistoryCell {
    HistoryCell::ToolCall {
        id: summary.to_string(),
        name: name.to_string(),
        input: serde_json::json!({ "summary": summary }),
        state: CallState::Running,
        expanded: false,
    }
}

fn tool_result_cell(_name: &str, is_error: bool, summary: &str) -> HistoryCell {
    HistoryCell::ToolResult {
        id: String::new(),
        result_text: summary.to_string(),
        is_error,
        expanded: false,
    }
}

/// The detail level: the open task, its live trace, and where the drill-down
/// sits. The stack is the path from the list down to the task on screen, so
/// `Esc` walks back up it one level at a time.
#[derive(Debug)]
pub struct TraceDetailPopup {
    /// The stack of tasks entered, outermost first. `last()` is what is shown.
    stack: Vec<String>,
    /// Scratch text for the message action, so a half-typed message survives a
    /// repaint but never a level change.
    input: String,
    /// The trace of the task on screen. Reset whenever the level changes, so a
    /// drill-down never shows the previous task's rows.
    feed: TraceFeed,
    /// Whether the children bar is expanded. `None` defers to the child count:
    /// up to three children are shown expanded, more collapse by default. Reset
    /// on every level change, since the new level has a different child list.
    children_expanded: Option<bool>,
}

impl TraceDetailPopup {
    pub fn new(task_id: String) -> Self {
        Self {
            stack: vec![task_id],
            input: String::new(),
            feed: TraceFeed::new(),
            children_expanded: None,
        }
    }

    pub fn task_id(&self) -> &str {
        self.stack
            .last()
            .map(String::as_str)
            .expect("a detail popup always has a task")
    }

    /// The breadcrumb path, outermost first. The last entry is the task on
    /// screen.
    pub fn stack(&self) -> &[String] {
        &self.stack
    }

    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn feed(&self) -> &TraceFeed {
        &self.feed
    }

    pub fn feed_mut(&mut self) -> &mut TraceFeed {
        &mut self.feed
    }

    /// Push a character into the message being composed.
    pub fn input_push(&mut self, ch: char) {
        self.input.push(ch);
    }

    /// Push pasted text into the message being composed.
    ///
    /// A single-line field cannot hold newlines, so a carriage return is
    /// dropped and a line feed becomes a space; everything else is appended
    /// verbatim.
    pub fn input_push_str(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '\r' => {}
                '\n' => self.input.push(' '),
                other => self.input.push(other),
            }
        }
    }

    /// Drop the last character of the message being composed. Deliberately not
    /// grapheme-aware: the popup's input is a one-shot intervention message, and
    /// the full editor upstream is what handles composition properly.
    pub fn input_backspace(&mut self) {
        self.input.pop();
    }

    /// Take the composed message, leaving the field empty.
    pub fn take_input(&mut self) -> String {
        std::mem::take(&mut self.input)
    }

    /// Whether the children bar is expanded for a task with `child_count`
    /// children. An unset preference tracks the count: up to three expand,
    /// more collapse.
    pub fn is_children_expanded(&self, child_count: usize) -> bool {
        self.children_expanded.unwrap_or(child_count <= 3)
    }

    /// Flip the children bar between collapsed and expanded. Only meaningful
    /// when there are children, but harmless otherwise.
    pub fn toggle_children_expanded(&mut self, child_count: usize) {
        let next = !self.is_children_expanded(child_count);
        self.children_expanded = Some(next);
    }

    /// Drill into a descendant, remembering where to return to. The trace is
    /// dropped because it belongs to the task being left.
    pub fn push(&mut self, task_id: String) {
        self.input.clear();
        self.feed = TraceFeed::new();
        self.children_expanded = None;
        self.stack.push(task_id);
    }

    /// Step back toward the list. Returns false when the detail is at its root,
    /// which tells the caller to fall back to the list.
    pub fn pop(&mut self) -> bool {
        if self.stack.len() <= 1 {
            return false;
        }
        self.input.clear();
        self.feed = TraceFeed::new();
        self.children_expanded = None;
        self.stack.pop();
        true
    }
}

/// The tasks of the current root's subtree, in the order the daemon reported
/// them (creation order), with the root itself excluded by the caller.
#[derive(Debug, Clone, Default)]
pub struct SubagentListState {
    pub items: Vec<SubagentListItem>,
    /// The root whose subtree these are. Children whose parent is the root are
    /// top-level rows; everyone else nests under their parent.
    pub root_task_id: Option<String>,
    /// Why the snapshot could not be fetched, when it could not. Distinct from
    /// an empty list: "no children" and "cannot reach the daemon" are not the
    /// same thing to show the user.
    pub fetch_error: Option<String>,
}

impl SubagentListState {
    #[allow(dead_code)] // Root-less constructor kept for fixtures; list uses `with_root`.
    pub fn new(items: Vec<SubagentListItem>) -> Self {
        Self {
            items,
            root_task_id: None,
            fetch_error: None,
        }
    }

    pub fn with_root(items: Vec<SubagentListItem>, root_task_id: Option<String>) -> Self {
        Self {
            items,
            root_task_id,
            fetch_error: None,
        }
    }

    /// A fetch that failed. Rendered as an explicit error, never as an empty
    /// list, so a dead daemon is not mistaken for plain inactivity.
    pub fn from_error(error: impl Into<String>) -> Self {
        Self {
            items: Vec::new(),
            root_task_id: None,
            fetch_error: Some(error.into()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn get(&self, task_id: &str) -> Option<&SubagentListItem> {
        self.items.iter().find(|item| item.task_id == task_id)
    }

    /// Sum of every task's input+output tokens.
    pub fn total_tokens(&self) -> u64 {
        self.items
            .iter()
            .map(|item| item.usage.total_tokens())
            .fold(0u64, u64::saturating_add)
    }

    /// How many tasks can still make progress.
    pub fn active_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| task_state_presentation(&item.state).is_active)
            .count()
    }

    /// Active children and grandchildren, for the status bar.
    #[allow(dead_code)] // Wired to the status bar in Task 6.
    pub fn activity(&self) -> SubagentActivitySummary {
        subagent_tree::summarize_activity(&self.items, self.root_task_id.as_deref())
    }
}

/// Completion is `success`, failure is `danger`, in-flight is `warn`, and an
/// unknown state must not be a raw ANSI slot. Reads the single state table so
/// this helper cannot drift from the list, detail, `/agents` and status bar.
#[cfg(test)] // Exercises that the state table maps onto the theme slots.
fn state_color_with(state: &str, theme: TuiTheme) -> Color {
    state_color_for(task_state_presentation(state).tone, theme)
}

/// Renders the subagent list with the given theme. Also paints the raised
/// surface.
///
/// Pure in `popup`/`children`/`area`/`theme`: the scroll window is computed
/// locally from the cursor (seeded by `scroll_top`) and never written back.
pub fn render_subagent_list_with(
    popup: &TraceListPopup,
    children: &SubagentListState,
    area: Rect,
    theme: TuiTheme,
) -> Paragraph<'static> {
    let nodes = popup.visible_nodes(children);
    let inner_width = area.width.saturating_sub(2) as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(error) = &children.fetch_error {
        lines.push(Line::styled(
            truncate_to_width(&format!("无法连接子 agent runtime：{error}"), inner_width),
            Style::default().fg(theme.danger),
        ));
    } else if nodes.is_empty() {
        let label = if popup.active_only && !children.is_empty() {
            "暂无进行中的子 agent"
        } else {
            "暂无子 agent"
        };
        lines.push(Line::styled(
            label.to_string(),
            Style::default().fg(theme.fg_faint),
        ));
    } else {
        let selected_index = selected_node_index(popup, &nodes);
        let (start, end) = list_window(popup.scroll_top, selected_index, nodes.len(), area);
        for (offset, node) in nodes[start..end].iter().enumerate() {
            let position = start + offset;
            let item = &children.items[node.item_index];
            let selected = position == selected_index;
            lines.push(subagent_main_row(item, node, selected, inner_width, theme));
            lines.push(subagent_sub_row(item, node, inner_width, theme));
        }
    }

    Paragraph::new(lines)
        .style(Style::new().bg(theme.bg_raised))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(list_top_title(popup, children, &nodes, area))
                .title_bottom(Line::raw(truncate_to_width(
                    "↑/↓(j/k) 选择 · Enter 详情 · Space/←→ 折叠 · f 筛选 · Tab 切页签 · Esc 关闭",
                    inner_width,
                ))),
        )
}

/// Index of the selected node within `nodes`, clamping a stale selection to 0.
fn selected_node_index(popup: &TraceListPopup, nodes: &[SubagentTreeNode]) -> usize {
    let Some(selected) = popup.selected_task_id.as_deref() else {
        return 0;
    };
    nodes
        .iter()
        .position(|node| node.task_id == selected)
        .unwrap_or(0)
        .min(nodes.len().saturating_sub(1))
}

/// The `[start..end)` slice of nodes to draw so the selected one is visible.
///
/// `seed_top` is the popup's remembered top (mouse scrolling); it is only a
/// starting point — the cursor always wins over a stale seed.
fn list_window(seed_top: usize, selected_index: usize, len: usize, area: Rect) -> (usize, usize) {
    let inner_height = area.height.saturating_sub(2) as usize;
    let items_per_page = (inner_height / 2).max(1);
    if len <= items_per_page {
        return (0, len);
    }
    let mut start = seed_top.min(len.saturating_sub(items_per_page));
    if selected_index < start {
        start = selected_index;
    }
    if selected_index >= start + items_per_page {
        start = selected_index + 1 - items_per_page;
    }
    let start = start.min(len.saturating_sub(items_per_page));
    let end = (start + items_per_page).min(len);
    (start, end)
}

/// The top border: totals, usage, filter hint and scroll position.
fn list_top_title(
    popup: &TraceListPopup,
    children: &SubagentListState,
    nodes: &[SubagentTreeNode],
    area: Rect,
) -> String {
    let total = children.len();
    let active = children.active_count();
    let mut title = format!("子 agent · 全部 {total} · 进行中 {active}");
    let total_tokens = children.total_tokens();
    if total_tokens > 0 {
        title.push_str(&format!(" · 总计 {}", format_tokens_compact(total_tokens)));
    }
    if popup.active_only {
        title.push_str(" [f 显示全部]");
    } else if active > 0 {
        title.push_str(" [f 仅看进行中]");
    }
    if !nodes.is_empty() {
        let inner_height = area.height.saturating_sub(2) as usize;
        let items_per_page = (inner_height / 2).max(1);
        if nodes.len() > items_per_page {
            let selected = selected_node_index(popup, nodes) + 1;
            title.push_str(&format!(" ({selected}/{})", nodes.len()));
        }
    }
    title
}

/// Main row of one node: marker, tree guides, state icon, role, title, tokens.
fn subagent_main_row(
    item: &SubagentListItem,
    node: &SubagentTreeNode,
    selected: bool,
    inner_width: usize,
    theme: TuiTheme,
) -> Line<'static> {
    let presentation = task_state_presentation(&item.state);
    let tone_color = state_color_for(presentation.tone, theme);
    let marker = if selected { "> " } else { "  " };
    let marker_style = if selected {
        Style::default().fg(theme.accent)
    } else {
        Style::default()
    };
    let prefix = tree_prefix(node.depth, node.is_last_sibling, &node.ancestor_guides);
    let icon = format!("{} ", presentation.icon);
    let role = format_role_badge(item.subagent_role)
        .map(|badge| format!("[{badge}] "))
        .unwrap_or_default();
    let collapse_hint = collapse_hint(node);
    let tokens = if item.usage.total_tokens() > 0 {
        format_tokens_compact(item.usage.total_tokens())
    } else {
        String::new()
    };

    let fixed_width = UnicodeWidthStr::width(marker)
        + UnicodeWidthStr::width(prefix.as_str())
        + UnicodeWidthStr::width(icon.as_str())
        + UnicodeWidthStr::width(role.as_str())
        + UnicodeWidthStr::width(collapse_hint.as_str());
    // Reserve the token column and one gap before it when there is one.
    let reserved = if tokens.is_empty() {
        0
    } else {
        UnicodeWidthStr::width(tokens.as_str()) + 1
    };
    let title_budget = inner_width.saturating_sub(fixed_width + reserved);
    let raw_title = item
        .objective
        .clone()
        .unwrap_or_else(|| short_task_id(&item.task_id).to_string());
    let title = truncate_to_width(&raw_title, title_budget);
    let used = fixed_width + UnicodeWidthStr::width(title.as_str());
    let padding = if tokens.is_empty() {
        String::new()
    } else {
        " ".repeat(
            inner_width
                .saturating_sub(used + UnicodeWidthStr::width(tokens.as_str()))
                .max(1),
        )
    };

    Line::from(vec![
        Span::styled(marker.to_string(), marker_style),
        Span::styled(prefix, Style::default().fg(theme.fg_faint)),
        Span::styled(icon, Style::default().fg(tone_color)),
        Span::styled(role, Style::default().fg(theme.accent)),
        Span::raw(title),
        Span::styled(collapse_hint, Style::default().fg(theme.fg_faint)),
        Span::raw(padding),
        Span::styled(tokens, Style::default().fg(theme.fg_faint)),
    ])
}

/// Second row of one node: aligned under the main row, state/step/model/id.
fn subagent_sub_row(
    item: &SubagentListItem,
    node: &SubagentTreeNode,
    inner_width: usize,
    theme: TuiTheme,
) -> Line<'static> {
    let presentation = task_state_presentation(&item.state);
    let has_visible_children = node.child_count > 0 && !node.collapsed;
    let prefix = subline_prefix(
        node.depth,
        node.is_last_sibling,
        &node.ancestor_guides,
        has_visible_children,
    );

    let mut parts: Vec<String> = Vec::new();
    match (presentation.is_active, item.last_step.as_deref()) {
        (true, Some(step)) => parts.push(format!("{} · {step}", presentation.label)),
        _ => {
            // A completed task says nothing on its subline (the checkmark and
            // row color already carry it); `completed_no_changes` still says so.
            if item.state == "completed" {
                // quiet on success
            } else if presentation.label == "未知状态" {
                // A state this build does not know: show the raw value rather
                // than a generic word, so a newer daemon's state is legible.
                parts.push(item.state.clone());
            } else {
                parts.push(presentation.label.to_string());
            }
        }
    }
    if let Some(model) = &item.model {
        parts.push(model.clone());
    }
    parts.push(short_task_id(&item.task_id).to_string());

    let body = parts.join(" · ");
    // The leading two columns are the subline's indentation, so the text itself
    // may only use what remains — otherwise it overflows under the right border.
    let text = truncate_to_width(&format!("{prefix}{body}"), inner_width.saturating_sub(2));
    Line::from(vec![
        Span::raw("  "),
        Span::styled(text, Style::default().fg(theme.fg_faint)),
    ])
}

/// The `(含 K 个孙任务[, M 进行中]) [▸]` hint on a collapsed parent row.
fn collapse_hint(node: &SubagentTreeNode) -> String {
    if !node.collapsed || node.child_count == 0 {
        return String::new();
    }
    if node.active_child_count > 0 {
        format!(
            " (含 {} 个孙任务，{} 进行中) [▸]",
            node.child_count, node.active_child_count
        )
    } else {
        format!(" (含 {} 个孙任务) [▸]", node.child_count)
    }
}

/// The children of `task_id`, in daemon order. The root's children are the
/// list's own items; anyone else's are found by parent, which is what makes the
/// drill-down a tree walk over one flat snapshot.
pub fn children_of<'a>(
    children: &'a SubagentListState,
    task_id: &str,
) -> Vec<&'a SubagentListItem> {
    children
        .items
        .iter()
        .filter(|item| item.parent_task_id.as_deref() == Some(task_id))
        .collect()
}

/// The tasks an `Enter` in the detail can open, in the order they are shown.
pub fn drill_targets<'a>(
    children: &'a SubagentListState,
    task_id: &str,
) -> Vec<&'a SubagentListItem> {
    children_of(children, task_id)
}

/// Draw the open task's live trace, its identity, and its direct children.
///
/// The trace body is rendered by [`HistoryView`], the same widget the main
/// transcript uses, so folding and scrolling behave identically in both places.
///
/// The fixed identity header height (border included).
const DETAIL_HEADER_H: u16 = 4;
/// The smallest the trace body may shrink to before the children bar degrades.
const DETAIL_TRACE_MIN: u16 = 3;

/// The section heights of the detail popup for a given `area.height`.
///
/// Pure layout math shared by the renderer and the input handlers: the scroll
/// clamp and the PageUp/PageDown step must use the TRACE body height, not the
/// whole popup. If they guessed independently they would drift, and the user
/// could never scroll to the top of a long trace (an over-large viewport makes
/// `max_scroll_offset` too small).
struct DetailSections {
    /// Height of the children bar, 0 when there is nothing to drill into or it
    /// was degraded away to keep the trace visible.
    bar_h: u16,
    /// Whether the children bar (if any) is drawn expanded.
    render_expanded: bool,
    /// Height budget for the trace row, border included.
    trace_h: u16,
    /// Height of the footer block, border included.
    footer_h: u16,
}

fn detail_sections(
    detail: &TraceDetailPopup,
    children: &SubagentListState,
    prompt: &DetailPrompt<'_>,
    area_height: u16,
) -> DetailSections {
    let task_id = detail.task_id().to_string();
    let targets = drill_targets(children, &task_id);
    let footer_h = footer_line_count(detail, prompt) as u16 + 2;

    // Decide the children bar's height. A task with more than three children
    // defaults to collapsed; the user can flip it. Any variant that would push
    // the trace below its minimum or clip the footer steps down: expanded ->
    // collapsed -> hidden.
    let preferred_expanded = detail.is_children_expanded(targets.len());
    let expanded_h = targets.len().min(5) as u16 + 2;
    let collapsed_h = 3u16;
    let fits = |bar_h: u16| DETAIL_HEADER_H + bar_h + DETAIL_TRACE_MIN + footer_h <= area_height;
    let (bar_h, render_expanded) = if targets.is_empty() {
        (0, false)
    } else if preferred_expanded && fits(expanded_h) {
        (expanded_h, true)
    } else if fits(collapsed_h) {
        (collapsed_h, false)
    } else {
        (0, false)
    };

    // The trace takes whatever the fixed sections leave, never below the drawn
    // minimum unless the whole popup is too short (then it is whatever remains).
    let trace_h = area_height
        .saturating_sub(DETAIL_HEADER_H)
        .saturating_sub(bar_h)
        .saturating_sub(footer_h);

    DetailSections {
        bar_h,
        render_expanded,
        trace_h,
        footer_h,
    }
}

/// The inner `(width, height)` of the detail popup's TRACE body, border
/// subtracted, for the area the detail is actually drawn in.
///
/// Callers that scroll the trace (`Up`/`Down`, `PageUp`/`PageDown`, the wheel)
/// must pass these dimensions to [`TraceFeed::scroll_clamped`] rather than the
/// whole popup size, or the clamp and the page step disagree with what is
/// rendered. This mirrors [`render_subagent_detail_with`]'s layout exactly.
pub fn detail_trace_viewport(
    detail: &TraceDetailPopup,
    children: &SubagentListState,
    prompt: &DetailPrompt<'_>,
    area: Rect,
) -> (u16, u16) {
    if area.width < 4 || area.height < 4 {
        return (area.width, 1);
    }
    let sections = detail_sections(detail, children, prompt, area.height);
    let width = area.width.saturating_sub(2);
    // The trace row has a border; the content is what lies inside it.
    let height = sections.trace_h.saturating_sub(2).max(1);
    (width, height)
}

/// Renders the open task's trace/detail with the given theme. The theme reaches
/// the embedded [`HistoryView`] too: a light popup around a dark-palette
/// transcript would be half-themed.
///
/// The layout is four optional sections: a fixed identity header, a children
/// bar only when there is something to drill into, the trace itself, and a
/// footer whose height is the number of lines it actually has. The footer is
/// never squeezed into a fixed box, because that is what used to clip the
/// `m 发消息 · k 取消` hints.
pub fn render_subagent_detail_with(
    f: &mut Frame,
    detail: &TraceDetailPopup,
    children: &SubagentListState,
    prompt: &DetailPrompt<'_>,
    area: Rect,
    theme: TuiTheme,
) {
    if area.width < 4 || area.height < 4 {
        return;
    }
    // Paint the whole popup as a raised card before any section renders, so the
    // block borders and the foreground-only `HistoryView` share one surface.
    f.render_widget(
        Block::default().style(Style::new().bg(theme.bg_raised)),
        area,
    );

    let task_id = detail.task_id().to_string();
    let targets = drill_targets(children, &task_id);

    let footer = footer_lines(detail, prompt, theme);
    // One source of truth for the section heights: the same helper the input
    // handlers use to size their scroll viewport.
    let DetailSections {
        bar_h,
        render_expanded,
        footer_h,
        ..
    } = detail_sections(detail, children, prompt, area.height);

    let mut constraints = vec![Constraint::Length(DETAIL_HEADER_H)];
    if bar_h > 0 {
        constraints.push(Constraint::Length(bar_h));
    }
    constraints.push(Constraint::Min(DETAIL_TRACE_MIN));
    constraints.push(Constraint::Length(footer_h));
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    let mut index = 0;

    // --- Header: breadcrumb title plus two identity rows. ---
    let inner_width = area.width.saturating_sub(2) as usize;
    let title = build_breadcrumb(detail.stack(), children, inner_width);
    f.render_widget(
        Paragraph::new(header_lines(&task_id, children, detail, theme, inner_width))
            .block(titled(&title)),
        rows[index],
    );
    index += 1;

    // --- Children bar, when the task has any. ---
    if bar_h > 0 {
        let bar = if render_expanded {
            expanded_children_bar(&targets, inner_width, theme)
        } else {
            collapsed_children_bar(&targets, inner_width, theme)
        };
        f.render_widget(bar, rows[index]);
        index += 1;
    }

    // --- The trace itself. ---
    if detail.feed().is_empty() {
        f.render_widget(
            Paragraph::new(Line::styled(
                "该任务暂无轨迹（可能尚未开始或已被清理）",
                Style::default().fg(theme.fg_faint),
            ))
            .block(titled("轨迹")),
            rows[index],
        );
    } else {
        let block = titled("轨迹");
        let inner = block.inner(rows[index]);
        f.render_widget(block, rows[index]);
        f.render_widget(
            HistoryView {
                state: detail.feed().history(),
                width: inner.width,
                // The transcript must follow the popup's palette, not a literal
                // DARK: otherwise a light terminal gets dark text in here.
                theme,
            },
            inner,
        );
    }
    index += 1;

    // --- Footer, sized to its own content. ---
    f.render_widget(Paragraph::new(footer).block(titled("")), rows[index]);
}

/// The transient state the detail footer needs from its owner: whether a
/// message is being typed, the pending cancel preview, a background-operation
/// label, and what the last action reported.
#[derive(Debug, Default, Clone, Copy)]
pub struct DetailPrompt<'a> {
    pub composing: bool,
    pub cancel_preview: Option<&'a CancelPreviewInfo>,
    pub busy_label: Option<&'a str>,
    pub status: Option<&'a str>,
}

/// The impact of cancelling a task, as the daemon's preview reported it. The
/// footer shows the counts and whether the scope includes descendants; the
/// token is carried so the confirming press can present it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelPreviewInfo {
    pub token: String,
    pub recursive: bool,
    pub affected_tasks: usize,
    pub unmerged_deliveries: usize,
}

fn titled(title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(title.to_string())
}

/// The breadcrumb title: the literal `全部`, then one segment per task on the
/// stack, joined by ` / `. A task's segment is its objective cut to 20 display
/// columns, or its short id when there is no objective. When the whole path is
/// wider than `max_width`, early segments are dropped from the left and an
/// ellipsis stands in for them; the current (trailing) segment is always kept.
fn build_breadcrumb(stack: &[String], children: &SubagentListState, max_width: usize) -> String {
    let mut segments: Vec<String> = vec!["全部".to_string()];
    for task_id in stack {
        let label = children
            .get(task_id)
            .and_then(|item| item.objective.as_deref())
            .map(|objective| truncate_to_width(objective, 20))
            .unwrap_or_else(|| short_task_id(task_id).to_string());
        segments.push(label);
    }

    let width_of = |parts: &[String]| -> usize {
        parts
            .iter()
            .map(|part| UnicodeWidthStr::width(part.as_str()))
            .sum::<usize>()
            + parts.len().saturating_sub(1) * 3 // " / " between parts
    };

    let mut dropped = false;
    // Keep at least the trailing (current) segment; drop earlier ones first.
    // Once a segment is dropped, the `"… / "` prefix costs four more columns,
    // so reserve it in the budget — otherwise the loop can stop early and the
    // final truncate would clip the current (trailing) task on the right.
    while width_of(&segments) + if dropped { 4 } else { 0 } > max_width && segments.len() > 1 {
        segments.remove(0);
        dropped = true;
    }
    let mut joined = segments.join(" / ");
    if dropped {
        joined = format!("… / {joined}");
    }
    truncate_to_width(&joined, max_width)
}

/// The two identity rows inside the header block.
fn header_lines(
    task_id: &str,
    children: &SubagentListState,
    detail: &TraceDetailPopup,
    theme: TuiTheme,
    inner_width: usize,
) -> Vec<Line<'static>> {
    let Some(item) = children.get(task_id) else {
        let line = truncate_to_width(
            &format!("{}（不在当前会话快照中）", short_task_id(task_id)),
            inner_width,
        );
        return vec![Line::raw(line)];
    };

    let presentation = task_state_presentation(&item.state);
    let tone = state_color_for(presentation.tone, theme);
    let objective = item
        .objective
        .clone()
        .unwrap_or_else(|| short_task_id(&item.task_id).to_string());
    let role = format_role_badge(item.subagent_role);
    // The icon and optional role badge precede the objective on this row, so
    // budget the objective against what is left or the line overflows the
    // inner width and gets hard-clipped by the right border.
    let prefix_width = UnicodeWidthStr::width(format!("{} ", presentation.icon).as_str())
        + role
            .as_ref()
            .map(|badge| UnicodeWidthStr::width(format!("[{badge}] ").as_str()))
            .unwrap_or(0);
    let objective_budget = inner_width.saturating_sub(prefix_width);
    let mut identity = vec![Span::styled(
        format!("{} ", presentation.icon),
        Style::default().fg(tone),
    )];
    if let Some(badge) = role {
        identity.push(Span::styled(
            format!("[{badge}] "),
            Style::default().fg(theme.accent),
        ));
    }
    identity.push(Span::raw(truncate_to_width(&objective, objective_budget)));

    // The state label; an unknown state shows the raw daemon value so a newer
    // daemon's state stays legible instead of reading "未知状态".
    let label = if presentation.label == "未知状态" {
        item.state.as_str()
    } else {
        presentation.label
    };
    let mut parts: Vec<String> = vec![label.to_string()];
    if let Some(model) = &item.model {
        parts.push(model.clone());
    }
    parts.push(short_task_id(&item.task_id).to_string());
    if item.usage.total_tokens() > 0 {
        parts.push(format!(
            "tokens {} (入 {} / 出 {} / 缓存 {})",
            format_tokens_compact(item.usage.total_tokens()),
            format_tokens_compact(item.usage.input_tokens),
            format_tokens_compact(item.usage.output_tokens),
            format_tokens_compact(item.usage.cache_read_tokens),
        ));
    }
    if detail.depth() > 1 {
        parts.push(format!("层级 {}", detail.depth()));
    }
    if detail.feed().row_count() > 0 {
        parts.push(format!("轨迹 {} 条", detail.feed().row_count()));
    }
    let subline = truncate_to_width(&parts.join(" · "), inner_width);

    vec![
        Line::from(identity),
        Line::styled(subline, Style::default().fg(theme.fg_faint)),
    ]
}

/// The children bar when collapsed: a border with the count and the `c` hint.
fn collapsed_children_bar(
    targets: &[&SubagentListItem],
    inner_width: usize,
    theme: TuiTheme,
) -> Paragraph<'static> {
    let active = targets
        .iter()
        .filter(|item| task_state_presentation(&item.state).is_active)
        .count();
    Paragraph::new(Line::styled(
        truncate_to_width(
            &format!("按 c 展开查看全部 {} 个下级子任务", targets.len()),
            inner_width,
        ),
        Style::default().fg(theme.fg_faint),
    ))
    .block(titled(&children_bar_title(targets.len(), active)))
}

/// The children bar when expanded: up to five rows, the numbers `1`-`9`
/// addressing a drill-down, and an ellipsis row when there are more.
fn expanded_children_bar(
    targets: &[&SubagentListItem],
    inner_width: usize,
    theme: TuiTheme,
) -> Paragraph<'static> {
    let active = targets
        .iter()
        .filter(|item| task_state_presentation(&item.state).is_active)
        .count();
    let shown = targets.len().min(5);
    let mut lines = Vec::with_capacity(shown);
    for (index, item) in targets.iter().take(shown).enumerate() {
        if targets.len() > 5 && index == shown - 1 {
            lines.push(Line::styled(
                truncate_to_width(&format!("… 共 {} 个下级子任务", targets.len()), inner_width),
                Style::default().fg(theme.fg_faint),
            ));
            continue;
        }
        lines.push(child_row(index + 1, item, inner_width, theme));
    }
    Paragraph::new(lines).block(titled(&children_bar_title(targets.len(), active)))
}

fn children_bar_title(count: usize, active: usize) -> String {
    if active > 0 {
        format!("下级子任务 ({count} · {active} 进行中)")
    } else {
        format!("下级子任务 ({count})")
    }
}

/// One numbered child row: `[k] {icon} [{Role}] {objective}  {tokens}`.
fn child_row(
    number: usize,
    item: &SubagentListItem,
    inner_width: usize,
    theme: TuiTheme,
) -> Line<'static> {
    let presentation = task_state_presentation(&item.state);
    let tone = state_color_for(presentation.tone, theme);
    let objective = item
        .objective
        .clone()
        .unwrap_or_else(|| short_task_id(&item.task_id).to_string());
    let role = format_role_badge(item.subagent_role)
        .map(|badge| format!("[{badge}] "))
        .unwrap_or_default();
    let tokens = if item.usage.total_tokens() > 0 {
        format_tokens_compact(item.usage.total_tokens())
    } else {
        String::new()
    };
    // Leave room for the number, icon, role and tokens; truncate the title.
    let fixed = UnicodeWidthStr::width("[0] ")
        + UnicodeWidthStr::width(presentation.icon)
        + 1
        + UnicodeWidthStr::width(role.as_str())
        + if tokens.is_empty() {
            0
        } else {
            tokens.len() + 2
        };
    let title_budget = inner_width.saturating_sub(fixed);
    let title = truncate_to_width(&objective, title_budget);

    let mut spans = vec![
        Span::styled(format!("[{number}] "), Style::default().fg(theme.accent)),
        Span::styled(format!("{} ", presentation.icon), Style::default().fg(tone)),
    ];
    if !role.is_empty() {
        spans.push(Span::styled(role, Style::default().fg(theme.accent)));
    }
    spans.push(Span::raw(title));
    if !tokens.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(tokens, Style::default().fg(theme.fg_faint)));
    }
    Line::from(spans)
}

/// How many rows [`footer_lines`] will produce for this state.
///
/// The footer height (and therefore the trace viewport) must match the drawn
/// footer exactly. Rather than duplicate the branching, the layout helper and
/// the renderer both derive the height from this one function, so a new footer
/// row can never silently overrun the space the layout reserved for it.
fn footer_line_count(detail: &TraceDetailPopup, prompt: &DetailPrompt<'_>) -> usize {
    let mut count = 0;
    if prompt.status.is_some() {
        count += 1;
    }
    if prompt.busy_label.is_some() {
        count += 1;
    }
    if prompt.composing {
        // The input row plus its `Enter 发送 · Esc 取消` hint.
        return count + 2;
    }
    if prompt.cancel_preview.is_some() {
        // The impact row plus the `y 确认 · r 切换递归 · 其他键放弃` hint.
        return count + 2;
    }
    let _ = detail;
    // The single default action-hint row.
    count + 1
}

/// The footer: the optional status/busy lines, then the action state
/// (composing, or the pending cancel confirmation) so the user can see what a
/// keypress will do. One `Line` per row; the caller sizes the footer to this
/// length (see [`footer_line_count`]) so nothing is ever clipped.
fn footer_lines(
    detail: &TraceDetailPopup,
    prompt: &DetailPrompt<'_>,
    theme: TuiTheme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(status) = prompt.status {
        lines.push(Line::styled(
            status.to_string(),
            Style::default().fg(theme.warn),
        ));
    }
    if let Some(busy) = prompt.busy_label {
        lines.push(Line::styled(
            busy.to_string(),
            Style::default().fg(theme.fg_faint),
        ));
    }
    if prompt.composing {
        lines.push(Line::from(vec![
            Span::styled("发消息> ", Style::default().fg(theme.accent)),
            Span::raw(detail.input().to_string()),
            Span::styled("_", Style::default().fg(theme.accent)),
        ]));
        lines.push(Line::styled(
            "Enter 发送 · Esc 取消",
            Style::default().fg(theme.fg_faint),
        ));
        return lines;
    }
    if let Some(preview) = prompt.cancel_preview {
        let scope = if preview.recursive {
            "含下级递归"
        } else {
            "仅本任务"
        };
        lines.push(Line::styled(
            format!(
                "将取消 {} 个任务（含 {} 个未合并交付）· 范围：{scope}",
                preview.affected_tasks, preview.unmerged_deliveries
            ),
            Style::default().fg(theme.danger),
        ));
        lines.push(Line::styled(
            "y 确认 · r 切换递归 · 其他键放弃",
            Style::default().fg(theme.fg_faint),
        ));
        return lines;
    }
    lines.push(Line::styled(
        "m 发消息 · k 取消 · Enter/1-9 进入子任务 · c 展开/收起子任务 · ↑↓/PgUp/PgDn/g/G 滚动 · Esc 返回",
        Style::default().fg(theme.fg_faint),
    ));
    lines
}

/// A single row as the stream delivers it: the same shape the daemon persists.
pub type TraceRow = yi_agent_store::ipc::IpcTraceRow;

/// Where the live trace comes from. A trait so the popup's subscription
/// bookkeeping can be tested without a daemon.
pub trait TraceSource {
    /// The rows already persisted for `task_id`, and the high-water mark they
    /// end at. The caller resumes the stream from that mark.
    fn snapshot(&mut self, task_id: &str) -> Result<(i64, Vec<TraceRow>), String>;
    /// Open a stream of rows written after `after_id`.
    fn subscribe(&mut self, task_id: &str, after_id: i64) -> Result<Box<dyn TraceRows>, String>;
}

/// One open trace stream. Implementations read without blocking.
pub trait TraceRows {
    /// The next row, or `None` when none has arrived yet or the stream ended.
    fn try_row(&mut self) -> Result<Option<TraceRow>, String>;
}

/// The real source: the daemon over its Unix socket.
pub struct IpcTraceSource {
    socket: std::path::PathBuf,
}

impl IpcTraceSource {
    pub fn new(socket: impl Into<std::path::PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }
}

impl TraceSource for IpcTraceSource {
    fn snapshot(&mut self, task_id: &str) -> Result<(i64, Vec<TraceRow>), String> {
        let snapshot = yi_agent_store::ipc::read_task_trace(&self.socket, task_id)
            .map_err(|error| error.to_string())?;
        Ok((snapshot.high_water_id, snapshot.rows))
    }

    fn subscribe(&mut self, task_id: &str, after_id: i64) -> Result<Box<dyn TraceRows>, String> {
        let subscription = yi_agent_store::ipc::subscribe_trace(
            &self.socket,
            after_id,
            &[task_id.to_owned()],
            &TRACE_FACT_KINDS.map(str::to_string),
        )
        .map_err(|error| error.to_string())?;
        // The TUI cannot block on a read, so the stream is polled instead.
        subscription
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        Ok(Box::new(IpcTraceRows { subscription }))
    }
}

struct IpcTraceRows {
    subscription: yi_agent_store::ipc::TraceSubscription,
}

impl TraceRows for IpcTraceRows {
    fn try_row(&mut self) -> Result<Option<TraceRow>, String> {
        self.subscription
            .try_row()
            .map_err(|error| error.to_string())
    }
}

/// Keeps at most one trace stream open, for the task on screen.
///
/// Opening a detail level opens exactly one stream; leaving it closes that
/// stream before the next one opens, so a drill-down never leaves a previous
/// task's rows arriving in the background. The manager is driven from the
/// event loop, once per frame, with whatever task is currently shown.
pub struct TraceStreams {
    source: Box<dyn TraceSource>,
    open: Option<OpenTrace>,
    /// Streams opened and closed so far, for tests and diagnostics.
    opened: usize,
}

struct OpenTrace {
    task_id: String,
    rows: Box<dyn TraceRows>,
}

impl TraceStreams {
    pub fn new(source: Box<dyn TraceSource>) -> Self {
        Self {
            source,
            open: None,
            opened: 0,
        }
    }

    /// How many streams have been opened so far.
    #[cfg(test)]
    pub fn opened_streams(&self) -> usize {
        self.opened
    }

    #[cfg(test)]
    pub fn open_task_id(&self) -> Option<&str> {
        self.open.as_ref().map(|open| open.task_id.as_str())
    }

    /// Drop any open stream. Called when the detail closes, so a stream never
    /// outlives the view it feeds: a stale one would otherwise be reused for a
    /// later visit to the same task and silently skip that visit's backlog.
    pub fn close(&mut self) {
        self.open = None;
    }

    /// Bring the stream in line with `want`, and append any new rows to `feed`.
    ///
    /// `want` is the task the detail is showing, or `None` when no detail is
    /// open. A change of task closes the old stream first.
    pub fn sync(&mut self, want: Option<&str>, feed: &mut TraceFeed, width: u16) {
        match want {
            None => self.close(),
            Some(task_id) => {
                if self.open.as_ref().map(|o| o.task_id.as_str()) != Some(task_id) {
                    self.open = self.open_stream(task_id, feed, width);
                }
            }
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        loop {
            match open.rows.try_row() {
                Ok(Some(row)) => feed.push_row(row.event_id, &row.kind, &row.payload_json, width),
                Ok(None) => break,
                Err(_) => {
                    // A broken stream is dropped; the next `sync` reopens it
                    // from the feed's high-water mark, so nothing is lost.
                    self.open = None;
                    break;
                }
            }
        }
    }

    /// Load the backlog and open one stream resuming after it. Returns `None`
    /// when even the backlog cannot be read, so the detail shows an empty view
    /// instead of failing.
    fn open_stream(
        &mut self,
        task_id: &str,
        feed: &mut TraceFeed,
        width: u16,
    ) -> Option<OpenTrace> {
        let (high_water, rows) = self.source.snapshot(task_id).ok()?;
        for row in rows {
            feed.push_row(row.event_id, &row.kind, &row.payload_json, width);
        }
        // The snapshot carries its own high-water mark; the feed may have folded
        // further rows already, so resume from whichever is later.
        let resume_after = high_water.max(feed.high_water_id());
        let rows = self.source.subscribe(task_id, resume_after).ok()?;
        self.opened += 1;
        Some(OpenTrace {
            task_id: task_id.to_owned(),
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item_with_parent(task_id: &str, parent: Option<&str>) -> SubagentListItem {
        SubagentListItem {
            task_id: task_id.into(),
            objective: None,
            state: "running".into(),
            last_step: None,
            active: true,
            parent_task_id: parent.map(str::to_string),
            subagent_role: None,
            model: None,
            usage: SubagentUsage::default(),
        }
    }

    fn item(task_id: &str, state: &str, active: bool) -> SubagentListItem {
        SubagentListItem {
            task_id: task_id.into(),
            objective: Some(format!("objective of {task_id}")),
            state: state.into(),
            last_step: None,
            active,
            parent_task_id: Some("root".into()),
            subagent_role: None,
            model: None,
            usage: SubagentUsage::default(),
        }
    }

    /// One tree row with everything the list renders set explicitly.
    #[allow(clippy::too_many_arguments)]
    fn tree_item(
        task_id: &str,
        parent: Option<&str>,
        state: &str,
        objective: Option<&str>,
        role: Option<SubagentRole>,
        model: Option<&str>,
        input_tokens: u64,
    ) -> SubagentListItem {
        SubagentListItem {
            task_id: task_id.into(),
            objective: objective.map(str::to_string),
            state: state.into(),
            last_step: None,
            active: task_state_presentation(state).is_active,
            parent_task_id: parent.map(str::to_string),
            subagent_role: role,
            model: model.map(str::to_string),
            usage: SubagentUsage {
                input_tokens,
                output_tokens: 0,
                cache_read_tokens: 0,
            },
        }
    }

    /// Render the list into an off-screen terminal and return its text with
    /// whitespace stripped, so CJK two-cell layout does not defeat substring
    /// assertions. One `\n` per terminal row.
    fn rendered_list(
        popup: &TraceListPopup,
        state: &SubagentListState,
        width: u16,
        height: u16,
    ) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let area = Rect::new(0, 0, width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        terminal
            .draw(|f| {
                f.render_widget(
                    render_subagent_list_with(popup, state, area, TuiTheme::DARK),
                    area,
                );
            })
            .expect("draw the list");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text.retain(|c| !c.is_whitespace());
        text
    }

    fn row(event_id: i64, fact: &TraceFact) -> (i64, String, String) {
        let kind = trace_fact_kind(fact).to_string();
        (event_id, kind, serde_json::to_string(fact).unwrap())
    }

    fn feed_from(rows: &[(i64, String, String)]) -> TraceFeed {
        let mut feed = TraceFeed::new();
        for (event_id, kind, payload) in rows {
            feed.push_row(*event_id, kind, payload, 80);
        }
        feed
    }

    #[test]
    fn a_trace_row_becomes_a_history_cell() {
        let rows = vec![
            row(1, &TraceFact::AssistantText { text: "hi".into() }),
            row(
                2,
                &TraceFact::ToolCall {
                    name: "bash".into(),
                    summary: "cargo test".into(),
                },
            ),
            row(
                3,
                &TraceFact::ToolResult {
                    name: "bash".into(),
                    is_error: true,
                    summary: "boom".into(),
                },
            ),
            row(
                4,
                &TraceFact::StateNote {
                    note: "completed".into(),
                },
            ),
        ];
        let feed = feed_from(&rows);
        assert_eq!(feed.high_water_id(), 4);
        assert_eq!(feed.row_count(), 4, "each kind takes exactly one cell");
        match &feed.history().cells[0] {
            HistoryCell::AssistantMessage { markdown } => assert_eq!(markdown, "hi"),
            other => panic!("assistant text must be an assistant message, got {other:?}"),
        }
        match &feed.history().cells[1] {
            HistoryCell::ToolCall { name, .. } => assert_eq!(name, "bash"),
            other => panic!("a tool call must be a tool call cell, got {other:?}"),
        }
        match &feed.history().cells[2] {
            HistoryCell::ToolResult { is_error, .. } => assert!(*is_error),
            other => panic!("a tool result must be a tool result cell, got {other:?}"),
        }
        match &feed.history().cells[3] {
            HistoryCell::Separator { label } => {
                assert_eq!(label.as_deref(), Some("· completed"));
            }
            other => panic!("a state note must be a separator, got {other:?}"),
        }
    }

    #[test]
    fn streaming_text_rows_merge_into_one_cell() {
        let rows = vec![
            row(
                1,
                &TraceFact::AssistantText {
                    text: "the first ".into(),
                },
            ),
            row(
                2,
                &TraceFact::AssistantText {
                    text: "and the second".into(),
                },
            ),
            row(
                3,
                &TraceFact::AssistantText {
                    text: " and third".into(),
                },
            ),
        ];
        let feed = feed_from(&rows);
        assert_eq!(feed.row_count(), 1, "one message, not one per row");
        match &feed.history().cells[0] {
            HistoryCell::AssistantMessage { markdown } => {
                assert_eq!(markdown, "the first and the second and third");
            }
            other => panic!("expected one assistant message, got {other:?}"),
        }
    }

    #[test]
    fn a_tool_call_ends_the_text_run_so_the_next_text_is_a_new_cell() {
        let rows = vec![
            row(
                1,
                &TraceFact::AssistantText {
                    text: "before".into(),
                },
            ),
            row(
                2,
                &TraceFact::ToolCall {
                    name: "bash".into(),
                    summary: "ls".into(),
                },
            ),
            row(
                3,
                &TraceFact::AssistantText {
                    text: "after".into(),
                },
            ),
        ];
        let feed = feed_from(&rows);
        assert_eq!(feed.row_count(), 3);
    }

    #[test]
    fn a_row_whose_kind_and_payload_disagree_is_dropped_without_advancing_the_mark() {
        let mut feed = TraceFeed::new();
        // A tool_call payload under an assistant_text kind is corrupt.
        let (_, _, payload) = row(
            7,
            &TraceFact::ToolCall {
                name: "bash".into(),
                summary: "ls".into(),
            },
        );
        feed.push_row(7, "assistant_text", &payload, 80);
        assert!(feed.is_empty(), "the mismatched row is not rendered");
        assert_eq!(
            feed.high_water_id(),
            7,
            "but it was seen, so it is not re-read"
        );
        feed.push_row(8, "assistant_text", "not json", 80);
        assert!(feed.is_empty());
    }

    #[test]
    fn esc_from_a_child_detail_returns_to_its_parent_agent() {
        let mut detail = TraceDetailPopup::new("parent".into());
        detail.push("child".into());
        detail.push("grandchild".into());
        assert_eq!(detail.task_id(), "grandchild");
        assert_eq!(detail.depth(), 3);

        assert!(detail.pop(), "grandchild -> child");
        assert_eq!(detail.task_id(), "child");
        assert!(detail.pop(), "child -> parent agent");
        assert_eq!(detail.task_id(), "parent", "back at the parent agent");
        assert!(!detail.pop(), "the parent agent is the last level");
    }

    /// A scripted source: the backlog, then the rows to stream.
    struct FakeSource {
        snapshot: Vec<(i64, String, String)>,
        high_water: i64,
        stream: Vec<(i64, String, String)>,
        subscribe_calls: std::rc::Rc<std::cell::Cell<usize>>,
    }

    struct FakeRows {
        rows: std::vec::IntoIter<(i64, String, String)>,
    }

    impl TraceRows for FakeRows {
        fn try_row(&mut self) -> Result<Option<TraceRow>, String> {
            Ok(self
                .rows
                .next()
                .map(|(event_id, kind, payload_json)| TraceRow {
                    event_id,
                    task_id: "task".into(),
                    kind,
                    payload_json,
                }))
        }
    }

    impl TraceSource for FakeSource {
        fn snapshot(&mut self, _task_id: &str) -> Result<(i64, Vec<TraceRow>), String> {
            Ok((
                self.high_water,
                self.snapshot
                    .iter()
                    .map(|(event_id, kind, payload_json)| TraceRow {
                        event_id: *event_id,
                        task_id: "task".into(),
                        kind: kind.clone(),
                        payload_json: payload_json.clone(),
                    })
                    .collect(),
            ))
        }

        fn subscribe(
            &mut self,
            _task_id: &str,
            _after_id: i64,
        ) -> Result<Box<dyn TraceRows>, String> {
            self.subscribe_calls.set(self.subscribe_calls.get() + 1);
            Ok(Box::new(FakeRows {
                rows: self.stream.clone().into_iter(),
            }))
        }
    }

    #[test]
    fn opening_a_detail_opens_exactly_one_trace_subscription() {
        let subscribe_calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let source = FakeSource {
            snapshot: vec![row(
                1,
                &TraceFact::AssistantText {
                    text: "backlog".into(),
                },
            )],
            high_water: 1,
            stream: vec![row(
                2,
                &TraceFact::StateNote {
                    note: "done".into(),
                },
            )],
            subscribe_calls: subscribe_calls.clone(),
        };
        let mut streams = TraceStreams::new(Box::new(source));
        let mut feed = TraceFeed::new();

        streams.sync(Some("task-1"), &mut feed, 80);
        assert_eq!(subscribe_calls.get(), 1, "one stream for the open detail");
        assert_eq!(
            feed.high_water_id(),
            2,
            "the backlog and the stream arrived"
        );
        assert_eq!(streams.open_task_id(), Some("task-1"));

        // Re-syncing the same task reuses the stream instead of reopening it.
        streams.sync(Some("task-1"), &mut feed, 80);
        assert_eq!(
            subscribe_calls.get(),
            1,
            "the same task is not re-subscribed"
        );
        assert_eq!(streams.opened_streams(), 1);

        // Leaving the detail drops the stream entirely.
        streams.sync(None, &mut feed, 80);
        assert_eq!(streams.open_task_id(), None);
    }

    #[test]
    fn closing_the_detail_drops_the_stream_so_reopening_replays_the_backlog() {
        let subscribe_calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let source = FakeSource {
            snapshot: vec![row(
                1,
                &TraceFact::AssistantText {
                    text: "backlog".into(),
                },
            )],
            high_water: 1,
            stream: Vec::new(),
            subscribe_calls: subscribe_calls.clone(),
        };
        let mut streams = TraceStreams::new(Box::new(source));
        let mut feed = TraceFeed::new();

        streams.sync(Some("task-1"), &mut feed, 80);
        assert_eq!(subscribe_calls.get(), 1);

        // The detail closes: the stream must go with it, or a reopen would
        // resume past a backlog the user never saw.
        streams.close();
        assert_eq!(streams.open_task_id(), None);

        // Reopening the same task opens a fresh stream rather than reusing a
        // stale one, so the backlog is delivered again.
        let mut reopened = TraceFeed::new();
        streams.sync(Some("task-1"), &mut reopened, 80);
        assert_eq!(subscribe_calls.get(), 2, "a reopen re-subscribes");
        assert_eq!(reopened.high_water_id(), 1, "the backlog is replayed");
        assert_eq!(reopened.row_count(), 1);
    }

    #[test]
    fn drilling_into_another_task_replaces_the_open_subscription() {
        let subscribe_calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let source = FakeSource {
            snapshot: Vec::new(),
            high_water: 0,
            stream: Vec::new(),
            subscribe_calls: subscribe_calls.clone(),
        };
        let mut streams = TraceStreams::new(Box::new(source));
        let mut feed = TraceFeed::new();

        streams.sync(Some("task-1"), &mut feed, 80);
        streams.sync(Some("task-2"), &mut feed, 80);

        assert_eq!(subscribe_calls.get(), 2, "a new task opens a new stream");
        assert_eq!(streams.open_task_id(), Some("task-2"));
        assert_eq!(
            streams.opened_streams(),
            2,
            "the previous stream was closed, not left running alongside"
        );
    }

    #[test]
    fn a_drill_down_lists_only_the_direct_children() {
        let state = SubagentListState::new(vec![
            item_with_parent("a", Some("root")),
            item_with_parent("b", Some("a")),
            item_with_parent("c", Some("a")),
            item_with_parent("d", Some("b")),
        ]);
        let children = children_of(&state, "a");
        assert_eq!(
            children
                .iter()
                .map(|i| i.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "c"],
            "only direct children"
        );
        assert!(children_of(&state, "d").is_empty());
    }

    fn tree_state() -> SubagentListState {
        SubagentListState::with_root(
            vec![
                tree_item(
                    "child",
                    Some("root"),
                    "running",
                    Some("child objective"),
                    Some(SubagentRole::Coding),
                    Some("claude-x"),
                    4_000,
                ),
                tree_item(
                    "g1",
                    Some("child"),
                    "running",
                    Some("first grandchild"),
                    Some(SubagentRole::Explore),
                    None,
                    1_000,
                ),
                tree_item(
                    "g2",
                    Some("child"),
                    "completed",
                    Some("second grandchild"),
                    None,
                    None,
                    500,
                ),
            ],
            Some("root".into()),
        )
    }

    /// [`tree_state`] plus a finished sibling *before* `child`, so `child` is no
    /// longer the first visible row. Tests that must prove a fallback lands on
    /// the collapsed parent (not simply on row 0) use this.
    fn tree_state_with_leading_sibling() -> SubagentListState {
        let mut items = vec![tree_item(
            "sibling",
            Some("root"),
            "completed",
            Some("leading sibling"),
            None,
            None,
            0,
        )];
        items.extend(tree_state().items);
        SubagentListState::with_root(items, Some("root".into()))
    }

    #[test]
    fn the_subagent_list_moves_within_its_bounds() {
        let state = tree_state();
        let mut popup = TraceListPopup::new();
        popup.reconcile(&state);
        assert_eq!(popup.selected_task_id.as_deref(), Some("child"));

        popup.move_up(&state);
        assert_eq!(popup.selected_task_id.as_deref(), Some("child"), "at top");
        popup.move_down(&state);
        assert_eq!(popup.selected_task_id.as_deref(), Some("g1"));
        popup.move_down(&state);
        assert_eq!(popup.selected_task_id.as_deref(), Some("g2"));
        popup.move_down(&state);
        assert_eq!(popup.selected_task_id.as_deref(), Some("g2"), "never past");

        let empty = SubagentListState::default();
        popup.move_down(&empty);
        assert_eq!(
            popup.selected_task_id.as_deref(),
            Some("g2"),
            "empty is a no-op"
        );
    }

    #[test]
    fn selected_id_addresses_the_item_under_the_cursor() {
        let state = tree_state();
        let mut popup = TraceListPopup::new();
        popup.reconcile(&state);
        popup.move_down(&state);
        assert_eq!(popup.selected_id(&state), Some("g1"));

        let empty = SubagentListState::default();
        let mut popup = TraceListPopup::new();
        popup.reconcile(&empty);
        assert_eq!(popup.selected_id(&empty), None);
    }

    // --- Task 2 brief cases: tree rendering, collapse, filter, viewport, error ---

    #[test]
    fn renders_parent_and_grandchild_with_tree_guides() {
        let state = tree_state();
        let mut popup = TraceListPopup::new();
        popup.reconcile(&state);
        let text = rendered_list(&popup, &state, 80, 12);

        assert!(
            text.contains("├─"),
            "a non-last grandchild draws ├─: {text}"
        );
        assert!(text.contains("└─"), "the last grandchild draws └─: {text}");
        assert!(text.contains("childobjective"), "parent objective: {text}");
        assert!(text.contains("[Coding]"), "parent role badge: {text}");
        assert!(text.contains("[Explore]"), "grandchild role badge: {text}");
        assert!(
            text.contains("firstgrandchild"),
            "grandchild objective: {text}"
        );
        assert!(
            text.contains("4k"),
            "parent total tokens right-aligned: {text}"
        );
        assert!(text.contains("全部3"), "header carries total: {text}");
        assert!(
            text.contains("进行中2"),
            "header carries active count: {text}"
        );
    }

    #[test]
    fn collapsing_parent_hides_grandchildren_and_moves_selection_to_parent() {
        // A leading sibling means `child` is not row 0: a bug that clamped the
        // fallback to `nodes[0]` would land on `sibling`, not the parent.
        let state = tree_state_with_leading_sibling();
        let mut popup = TraceListPopup::new();
        popup.reconcile(&state);
        assert_eq!(
            popup.selected_task_id.as_deref(),
            Some("sibling"),
            "reconcile selects the first row"
        );
        // Move onto the grandchild whose parent we will collapse.
        popup.move_down(&state); // child
        popup.move_down(&state); // g1
        popup.move_down(&state); // g2
        assert_eq!(
            popup.selected_task_id.as_deref(),
            Some("g2"),
            "start on a grandchild"
        );

        popup.collapsed.insert("child".into());
        popup.reconcile(&state);
        assert_eq!(
            popup.selected_task_id.as_deref(),
            Some("child"),
            "the hidden grandchild falls back to its collapsed parent, not row 0"
        );

        let text = rendered_list(&popup, &state, 80, 14);
        assert!(
            !text.contains("firstgrandchild"),
            "a collapsed parent hides its grandchildren: {text}"
        );
        assert!(
            text.contains("含2个孙任务，1进行中"),
            "the collapsed row counts them and how many run: {text}"
        );
        assert!(text.contains("[▸]"), "and marks itself collapsed: {text}");
    }

    #[test]
    fn active_only_keeps_parent_path_and_auto_resets_when_empty() {
        // The parent is finished but a grandchild still runs: the parent path
        // must survive the filter so the live grandchild is reachable.
        let mut items = tree_state().items;
        items[0].state = "completed".into();
        items[0].active = false;
        let running = SubagentListState::with_root(items, Some("root".into()));

        let mut popup = TraceListPopup {
            active_only: true,
            ..TraceListPopup::new()
        };
        popup.reconcile(&running);
        let visible = popup.visible_nodes(&running);
        let ids: Vec<_> = visible.iter().map(|n| n.task_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["child", "g1"],
            "parent path keeps the live grandchild"
        );

        // Everything terminal: reconcile turns the filter back off instead of
        // showing an empty list.
        let all_done = SubagentListState::with_root(
            tree_state()
                .items
                .into_iter()
                .map(|mut item| {
                    item.state = "completed".into();
                    item.active = false;
                    item
                })
                .collect(),
            Some("root".into()),
        );
        popup.reconcile(&all_done);
        assert!(
            !popup.active_only,
            "no active tasks -> filter self-disables"
        );
        assert_eq!(
            popup.visible_nodes(&all_done).len(),
            3,
            "and the full list is shown again"
        );
    }

    #[test]
    fn list_viewport_scrolls_to_keep_selected_item_visible() {
        // Six root tasks; height 8 leaves inner 6 rows = 3 two-row nodes.
        let items: Vec<_> = (0..6)
            .map(|i| {
                tree_item(
                    &format!("t{i}"),
                    Some("root"),
                    "running",
                    Some(&format!("objective number {i}")),
                    None,
                    None,
                    0,
                )
            })
            .collect();
        let state = SubagentListState::with_root(items, Some("root".into()));
        let mut popup = TraceListPopup::new();
        popup.reconcile(&state);
        for _ in 0..4 {
            popup.move_down(&state);
        }
        assert_eq!(popup.selected_task_id.as_deref(), Some("t4"));

        let text = rendered_list(&popup, &state, 80, 8);
        assert!(
            text.contains("objectivenumber4"),
            "the 5th item is visible: {text}"
        );
        assert!(
            !text.contains("objectivenumber0"),
            "the first item scrolled out of view: {text}"
        );
        assert!(
            text.contains("(5/6)"),
            "header shows the scroll position: {text}"
        );
    }

    #[test]
    fn fetch_error_is_distinguished_from_empty_list() {
        let popup = TraceListPopup::new();
        let error = SubagentListState::from_error("socket refused");
        let text = rendered_list(&popup, &error, 80, 8);
        assert!(
            text.contains("无法连接子agentruntime"),
            "explicit error: {text}"
        );
        assert!(text.contains("socketrefused"), "carries the reason: {text}");
        assert!(!text.contains("暂无子agent"), "not mistaken for empty");

        let empty = SubagentListState::default();
        let text = rendered_list(&popup, &empty, 80, 8);
        assert!(text.contains("暂无子agent"), "empty says so: {text}");
    }

    #[test]
    fn selection_sticks_to_task_id_across_snapshot_refresh() {
        let state = tree_state();
        let mut popup = TraceListPopup::new();
        popup.reconcile(&state);
        popup.move_down(&state);
        assert_eq!(popup.selected_task_id.as_deref(), Some("g1"));

        // A refresh inserts a new first sibling ahead of everything.
        let mut items = state.items.clone();
        items.insert(
            0,
            tree_item(
                "new",
                Some("root"),
                "running",
                Some("brand new"),
                None,
                None,
                0,
            ),
        );
        let refreshed = SubagentListState::with_root(items, Some("root".into()));
        popup.reconcile(&refreshed);
        assert_eq!(
            popup.selected_task_id.as_deref(),
            Some("g1"),
            "the cursor follows the task, not the index"
        );
    }

    /// `state_color` fell back to `Color::DarkGray` (2.34:1 on dark).
    #[test]
    fn unknown_state_uses_theme_faint() {
        assert_eq!(
            state_color_with("no_such_state", TuiTheme::DARK),
            TuiTheme::DARK.fg_faint
        );
        assert_eq!(
            state_color_with("no_such_state", TuiTheme::LIGHT),
            TuiTheme::LIGHT.fg_faint
        );
        assert_eq!(
            state_color_with("completed", TuiTheme::LIGHT),
            TuiTheme::LIGHT.success
        );
        assert_eq!(
            state_color_with("failed", TuiTheme::LIGHT),
            TuiTheme::LIGHT.danger
        );
        assert_eq!(
            state_color_with("running", TuiTheme::LIGHT),
            TuiTheme::LIGHT.warn
        );
    }

    /// Draw the detail at `theme` and hand back the buffer, so color
    /// assertions can read the cells the frame actually painted.
    fn drawn_detail(
        detail: &TraceDetailPopup,
        state: &SubagentListState,
        prompt: &DetailPrompt<'_>,
        theme: TuiTheme,
        width: u16,
        height: u16,
    ) -> ratatui::buffer::Buffer {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        terminal
            .draw(|f| {
                let area = f.area();
                render_subagent_detail_with(f, detail, state, prompt, area, theme);
            })
            .expect("draw the detail");
        terminal.backend().buffer().clone()
    }

    fn any_cell_has_fg(buffer: &ratatui::buffer::Buffer, color: Color) -> bool {
        (0..buffer.area.height).any(|y| (0..buffer.area.width).any(|x| buffer[(x, y)].fg == color))
    }

    /// Whether `color` appears in the rows from `first_row` down.
    ///
    /// `any_cell_has_fg` scans the whole frame, and the header already paints
    /// `warn` and `fg_faint`, so a whole-buffer assertion on either slot is
    /// satisfied by the header alone and cannot fail when the footer regresses.
    /// The footer is `Constraint::Length(4)`, so passing `height - 4` scopes an
    /// assertion to the footer region and nothing else.
    fn any_cell_has_fg_in_rows(
        buffer: &ratatui::buffer::Buffer,
        color: Color,
        first_row: u16,
    ) -> bool {
        (first_row..buffer.area.height)
            .any(|y| (0..buffer.area.width).any(|x| buffer[(x, y)].fg == color))
    }

    /// The detail used raw ANSI slots (`Yellow` / `Red` / `Cyan` / `DarkGray`),
    /// so a light terminal got a footer that ranged from muddy to invisible.
    ///
    /// Each prompt state is drawn on its own so a taller footer state does not
    /// push another state's rows out of the frame.
    #[test]
    fn the_detail_header_and_footer_use_the_passed_theme() {
        let state = SubagentListState::new(vec![item("task-1", "running", true)]);
        let detail = TraceDetailPopup::new("task-1".into());

        // Composing: the prompt and caret are accent, the hint under it and the
        // empty-trace notice are faint.
        let composing = DetailPrompt {
            composing: true,
            cancel_preview: None,
            busy_label: None,
            status: None,
        };
        let light = drawn_detail(&detail, &state, &composing, TuiTheme::LIGHT, 80, 20);
        // The composing footer is 4 rows (border + 2 text), so row 16 is its
        // first row; the header's colors must not satisfy these two assertions.
        let footer = 20 - 4;
        assert!(
            any_cell_has_fg(&light, TuiTheme::LIGHT.accent),
            "the 发消息> prompt and caret must use the light accent slot"
        );
        assert!(
            any_cell_has_fg_in_rows(&light, TuiTheme::LIGHT.fg_faint, footer),
            "the muted hint must use the light faint slot in the footer"
        );
        for raw in [Color::Yellow, Color::Red, Color::Cyan, Color::DarkGray] {
            assert!(
                !any_cell_has_fg(&light, raw),
                "{raw:?} is a raw ANSI slot and must not survive theming"
            );
        }

        // A pending cancel preview and the last action's status are the rows
        // the footer shows when nothing is being typed.
        let preview = CancelPreviewInfo {
            token: "t".into(),
            recursive: false,
            affected_tasks: 2,
            unmerged_deliveries: 0,
        };
        let confirming = DetailPrompt {
            composing: false,
            cancel_preview: Some(&preview),
            busy_label: None,
            status: Some("继续按 y 确认取消 task-1"),
        };
        let light = drawn_detail(&detail, &state, &confirming, TuiTheme::LIGHT, 80, 20);
        // That footer is 5 rows; scope the assertions to its first row.
        let footer = 20 - 5;
        assert!(
            any_cell_has_fg_in_rows(&light, TuiTheme::LIGHT.warn, footer),
            "the advisory status line must use the light warn slot in the footer"
        );
        assert!(
            any_cell_has_fg_in_rows(&light, TuiTheme::LIGHT.danger, footer),
            "the pending-cancel line must use the light danger slot in the footer"
        );
        for raw in [Color::Yellow, Color::Red, Color::Cyan, Color::DarkGray] {
            assert!(
                !any_cell_has_fg(&light, raw),
                "{raw:?} is a raw ANSI slot and must not survive theming"
            );
        }

        // Dark keeps the historical look: same slots, dark values.
        let dark = drawn_detail(&detail, &state, &composing, TuiTheme::DARK, 80, 20);
        assert!(any_cell_has_fg(&dark, TuiTheme::DARK.accent));
        assert!(!any_cell_has_fg(&dark, TuiTheme::LIGHT.accent));
    }

    /// `app.rs` clears the popup area with `Clear`, which resets every cell to
    /// the terminal default. Nothing but the list view repainted a surface, so
    /// on a light terminal the detail's card was invisible: it sat on the same
    /// white as the transcript behind it.
    ///
    /// The sample cells are text-free on purpose (`symbol()` is asserted to be
    /// a space first), so this is an assertion about the background rather than
    /// about a glyph. It is not an exhaustive scan: `Buffer::set_stringn` calls
    /// `Cell::reset()` on the trailing half of a two-cell CJK glyph, so those
    /// cells report `bg = Reset` in every themed popup in this crate.
    #[test]
    fn the_detail_paints_the_theme_raised_surface_behind_every_section() {
        let state = SubagentListState::new(vec![item("task-1", "running", true)]);
        let mut detail = TraceDetailPopup::new("task-1".into());
        let payload = serde_json::to_string(&TraceFact::AssistantText {
            text: "short".into(),
        })
        .unwrap();
        detail
            .feed_mut()
            .push_row(1, "assistant_text", &payload, 70);
        assert!(!detail.feed().is_empty(), "the feed must render a body");
        let prompt = DetailPrompt::default();

        // (x, y) at 120x20: the header's identity row, the trace body (filled
        // by `HistoryView`, which paints foregrounds only), and the footer.
        // The viewport is 120 wide so the footer hint row ends before the right
        // edge and the sampled cell stays blank.
        let buffer = drawn_detail(&detail, &state, &prompt, TuiTheme::LIGHT, 120, 20);
        for (x, y) in [(118, 1), (118, 6), (118, 18)] {
            assert_eq!(buffer[(x, y)].symbol(), " ", "({x}, {y}) must be blank");
            assert_eq!(
                buffer[(x, y)].bg,
                TuiTheme::LIGHT.bg_raised,
                "({x}, {y}) must be painted as the raised card"
            );
        }

        let dark = drawn_detail(&detail, &state, &prompt, TuiTheme::DARK, 120, 20);
        assert_eq!(dark[(118, 1)].bg, TuiTheme::DARK.bg_raised);
        assert_ne!(
            dark[(118, 1)].bg,
            TuiTheme::LIGHT.bg_raised,
            "the card surface must follow the passed theme"
        );
    }

    /// The embedded `HistoryView` was constructed with a literal
    /// `TuiTheme::DARK`, so a light terminal got dark-palette transcript text
    /// inside a light popup. Inline code carries the accent slot, which makes
    /// the transcript's palette observable through the frame.
    #[test]
    fn the_detail_trace_body_uses_the_passed_theme() {
        let state = SubagentListState::new(vec![item("task-1", "running", true)]);
        let mut detail = TraceDetailPopup::new("task-1".into());
        let payload = serde_json::to_string(&TraceFact::AssistantText {
            text: "run `cargo test` first".into(),
        })
        .unwrap();
        detail
            .feed_mut()
            .push_row(1, "assistant_text", &payload, 70);
        assert!(!detail.feed().is_empty(), "the feed must render a body");

        let prompt = DetailPrompt::default();
        let light = drawn_detail(&detail, &state, &prompt, TuiTheme::LIGHT, 80, 20);
        assert!(
            any_cell_has_fg(&light, TuiTheme::LIGHT.accent),
            "inline code in the transcript must use the light accent"
        );
        assert!(
            !any_cell_has_fg(&light, TuiTheme::DARK.accent),
            "the transcript must not keep the dark palette inside a light popup"
        );

        let dark = drawn_detail(&detail, &state, &prompt, TuiTheme::DARK, 80, 20);
        assert!(
            any_cell_has_fg(&dark, TuiTheme::DARK.accent),
            "the dark theme still resolves the transcript through DARK"
        );
    }

    #[test]
    fn the_detail_returns_to_the_parent_agent_before_the_list() {
        let mut detail = TraceDetailPopup::new("parent".into());
        assert_eq!(detail.task_id(), "parent");
        assert_eq!(detail.depth(), 1);

        detail.push("grandchild".into());
        assert_eq!(detail.task_id(), "grandchild");
        assert_eq!(detail.depth(), 2);

        assert!(detail.pop(), "returns to the parent agent");
        assert_eq!(detail.task_id(), "parent");
        assert!(!detail.pop(), "the outermost level falls back to the list");
        assert_eq!(detail.task_id(), "parent", "and does not lose its task");
    }

    #[test]
    fn a_finished_child_stays_listed_but_reports_no_current_step() {
        let running = item("a", "running", true);
        let done = item("b", "completed", false);
        assert!(!running.is_finished());
        assert!(done.is_finished());

        let state = SubagentListState::new(vec![running, done]);
        assert_eq!(state.len(), 2, "a finished child is not dropped");
        assert!(state.get("b").is_some());
    }

    /// Render the detail into an off-screen terminal and hand back its text,
    /// with whitespace removed.
    ///
    /// A width-2 CJK glyph occupies two cells, and the buffer reports the
    /// trailing cell as a space, so a literal substring match would fail on
    /// every Chinese label. Stripping whitespace makes the assertion about the
    /// text, not about how ratatui lays it out.
    fn rendered_detail(detail: &TraceDetailPopup, state: &SubagentListState) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).expect("test backend");
        terminal
            .draw(|f| {
                let area = f.area();
                render_subagent_detail_with(
                    f,
                    detail,
                    state,
                    &DetailPrompt::default(),
                    area,
                    TuiTheme::DARK,
                );
            })
            .expect("draw the detail");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text.retain(|c| !c.is_whitespace());
        text
    }

    #[test]
    fn the_detail_shows_the_open_task_and_its_state() {
        let state = SubagentListState::new(vec![item("task-1", "running", true)]);
        let detail = TraceDetailPopup::new("task-1".into());
        let text = rendered_detail(&detail, &state);
        assert!(text.contains("task-1"), "shows the short id: {text}");
        assert!(text.contains("运行中"), "shows the state label: {text}");
        assert!(text.contains("objectiveoftask-1"), "shows the objective");
        assert!(text.contains("暂无轨迹"), "an empty trace says so");
    }

    #[test]
    fn the_detail_says_so_when_the_task_is_not_in_the_list() {
        let state = SubagentListState::new(vec![item("task-1", "running", true)]);
        let detail = TraceDetailPopup::new("task-9".into());
        let text = rendered_detail(&detail, &state);
        assert!(text.contains("task-9"));
        assert!(
            text.contains("不在当前会话快照中"),
            "says the task is not in the snapshot"
        );
    }

    #[test]
    fn the_list_renders_the_objective_state_and_id_of_every_child() {
        let mut finished = item("task-2", "completed", false);
        finished.last_step = Some("should not render as a current step".into());
        let state = SubagentListState::new(vec![item("task-1", "running", true), finished]);
        let text = rendered_list(&TraceListPopup::new(), &state, 80, 10);
        assert!(text.contains("objectiveoftask-1"), "shows the objective");
        assert!(text.contains("task-2"), "the finished child stays listed");
        assert!(
            !text.contains("should not render as a current step"),
            "a finished child must not advertise a current step"
        );
        // Success is quiet on the subline: the ✓ icon and color carry it, so
        // the word "已完成" is deliberately not printed.
        assert!(
            !text.contains("已完成"),
            "a completed row does not repeat its success label: {text}"
        );
    }

    #[test]
    fn an_empty_list_says_so_instead_of_rendering_a_blank_box() {
        let state = SubagentListState::new(Vec::new());
        let text = rendered_list(&TraceListPopup::new(), &state, 80, 6);
        assert!(text.contains("暂无子agent"));
    }

    // --- Task 3 brief cases: breadcrumb, footer, children bar, cancel, backfill, scroll ---

    fn detail_text_at(
        detail: &TraceDetailPopup,
        state: &SubagentListState,
        prompt: &DetailPrompt<'_>,
        width: u16,
        height: u16,
    ) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        terminal
            .draw(|f| {
                let area = f.area();
                render_subagent_detail_with(f, detail, state, prompt, area, TuiTheme::DARK);
            })
            .expect("draw the detail");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text.retain(|c| !c.is_whitespace());
        text
    }

    #[test]
    fn detail_header_renders_breadcrumb_and_truncates_left_when_narrow() {
        let state = SubagentListState::new(vec![
            item("child", "running", true),
            item("grandchild", "running", true),
        ]);
        let mut detail = TraceDetailPopup::new("child".into());
        detail.push("grandchild".into());

        // Wide: the whole path is drawn.
        let wide = detail_text_at(&detail, &state, &DetailPrompt::default(), 100, 16);
        assert!(wide.contains("全部"), "breadcrumb starts at 全部: {wide}");
        assert!(
            wide.contains("objectiveofchild"),
            "the parent segment is the objective: {wide}"
        );
        assert!(
            wide.contains("objectiveofgrandchild"),
            "the current segment is on screen: {wide}"
        );

        // Narrow: earlier segments are dropped from the left, but the current
        // task's segment survives.
        let narrow = detail_text_at(&detail, &state, &DetailPrompt::default(), 32, 16);
        assert!(
            narrow.contains("objectiveofgrandchild"),
            "the trailing segment is always kept: {narrow}"
        );
        assert!(
            !narrow.contains("objectiveofchild"),
            "an early segment is dropped when the path is too wide: {narrow}"
        );
        assert!(
            narrow.contains("…"),
            "the dropped prefix is marked with an ellipsis: {narrow}"
        );
    }

    #[test]
    fn breadcrumb_drops_left_and_keeps_trailing_when_prefix_would_overflow() {
        // No objectives, so each segment falls back to its short id:
        // 全部(4) / child(5) / grandchi(8). Segments after dropping 全部 are 16
        // wide; at max_width 18 the buggy loop stopped there, but the `… / `
        // prefix pushes the result to 20 and the trailing task gets clipped.
        let state = SubagentListState::new(vec![
            item_with_parent("child", Some("root")),
            item_with_parent("grandchild", Some("child")),
        ]);
        let breadcrumb = build_breadcrumb(&["child".into(), "grandchild".into()], &state, 18);
        assert!(
            breadcrumb.starts_with("… / "),
            "an early segment is dropped from the left: {breadcrumb}"
        );
        assert!(
            breadcrumb.ends_with("grandchi"),
            "the trailing task survives intact: {breadcrumb}"
        );
        assert!(
            !breadcrumb.ends_with('…'),
            "the trailing segment is not right-clipped: {breadcrumb}"
        );
    }

    #[test]
    fn detail_footer_never_clips_action_hints_even_with_status() {
        // Four children default to collapsed, but the status line and the
        // multi-line footer must all still fit without cutting off the hints.
        let items: Vec<_> = (0..4)
            .map(|i| item_with_parent(&format!("g{i}"), Some("child")))
            .collect();
        let state = SubagentListState::new(items);
        let detail = TraceDetailPopup::new("child".into());
        let prompt = DetailPrompt {
            composing: false,
            cancel_preview: None,
            busy_label: None,
            status: Some("已取消该次操作"),
        };
        let text = detail_text_at(&detail, &state, &prompt, 80, 20);
        assert!(text.contains("已取消该次操作"), "status is drawn: {text}");
        assert!(
            text.contains("m发消息"),
            "the message hint survives: {text}"
        );
        assert!(text.contains("k取消"), "the cancel hint survives: {text}");
    }

    #[test]
    fn detail_children_bar_auto_expands_up_to_three_and_collapses_above_three() {
        // Three children: expanded by default, numbered [1]..[3].
        let three: Vec<_> = (0..3)
            .map(|i| item_with_parent(&format!("g{i}"), Some("child")))
            .collect();
        let state = SubagentListState::new(three);
        let detail = TraceDetailPopup::new("child".into());
        assert!(detail.is_children_expanded(3), "<= 3 expands by default");
        let text = detail_text_at(&detail, &state, &DetailPrompt::default(), 80, 24);
        for n in 1..=3 {
            assert!(
                text.contains(&format!("[{n}]")),
                "child {n} is numbered: {text}"
            );
        }

        // Four children: collapsed by default, with the `c` hint.
        let four: Vec<_> = (0..4)
            .map(|i| item_with_parent(&format!("g{i}"), Some("child")))
            .collect();
        let state = SubagentListState::new(four);
        let mut detail = TraceDetailPopup::new("child".into());
        assert!(!detail.is_children_expanded(4), "> 3 collapses by default");
        let text = detail_text_at(&detail, &state, &DetailPrompt::default(), 80, 24);
        assert!(
            text.contains("按c展开"),
            "a collapsed bar hints at c: {text}"
        );
        assert!(
            !text.contains("[1]"),
            "a collapsed bar does not number children: {text}"
        );
        assert!(
            text.contains("4·"),
            "a collapsed bar still counts the active children: {text}"
        );
        assert!(
            text.contains("进行中"),
            "a collapsed bar surfaces the in-flight count: {text}"
        );

        // Toggling expands it, and the numbering appears.
        detail.toggle_children_expanded(4);
        assert!(detail.is_children_expanded(4), "the toggle expands");
        let text = detail_text_at(&detail, &state, &DetailPrompt::default(), 80, 24);
        assert!(text.contains("[1]"), "expanded shows numbers: {text}");
        assert!(!text.contains("按c展开"), "and drops the collapsed hint");
    }

    #[test]
    fn detail_cancel_preview_shows_affected_count_and_recursive_toggle() {
        let state = SubagentListState::new(vec![item("task-1", "running", true)]);
        let detail = TraceDetailPopup::new("task-1".into());
        let preview = CancelPreviewInfo {
            token: "tok".into(),
            recursive: true,
            affected_tasks: 3,
            unmerged_deliveries: 1,
        };
        let prompt = DetailPrompt {
            composing: false,
            cancel_preview: Some(&preview),
            busy_label: None,
            status: None,
        };
        let text = detail_text_at(&detail, &state, &prompt, 80, 20);
        assert!(text.contains("3个任务"), "shows the affected count: {text}");
        assert!(
            text.contains("1个未合并交付"),
            "shows unmerged deliveries: {text}"
        );
        assert!(
            text.contains("含下级递归"),
            "recursive scope is shown: {text}"
        );
        assert!(
            text.contains("r切换递归"),
            "offers the recursive toggle: {text}"
        );

        // A non-recursive preview says so and counts zero deliveries.
        let preview = CancelPreviewInfo {
            token: "tok".into(),
            recursive: false,
            affected_tasks: 1,
            unmerged_deliveries: 0,
        };
        let prompt = DetailPrompt {
            composing: false,
            cancel_preview: Some(&preview),
            busy_label: None,
            status: None,
        };
        let text = detail_text_at(&detail, &state, &prompt, 80, 20);
        assert!(text.contains("仅本任务"), "non-recursive scope: {text}");
        assert!(text.contains("0个未合并交付"), "zero deliveries: {text}");
    }

    #[test]
    fn tool_result_backfills_previous_running_tool_call_state() {
        let mut feed = TraceFeed::new();
        feed.push_fact(
            &TraceFact::ToolCall {
                name: "bash".into(),
                summary: "cargo test".into(),
            },
            80,
        );
        // Success result: the call flips to Success.
        feed.push_fact(
            &TraceFact::ToolResult {
                name: "bash".into(),
                is_error: false,
                summary: "ok".into(),
            },
            80,
        );
        match &feed.history().cells[0] {
            HistoryCell::ToolCall { state, .. } => {
                assert_eq!(*state, CallState::Success, "a clean result is Success")
            }
            other => panic!("expected the tool call cell, got {other:?}"),
        }

        // Error result: the call flips to Failed.
        let mut feed = TraceFeed::new();
        feed.push_fact(
            &TraceFact::ToolCall {
                name: "bash".into(),
                summary: "cargo test".into(),
            },
            80,
        );
        feed.push_fact(
            &TraceFact::ToolResult {
                name: "bash".into(),
                is_error: true,
                summary: "boom".into(),
            },
            80,
        );
        match &feed.history().cells[0] {
            HistoryCell::ToolCall { state, .. } => {
                assert_eq!(*state, CallState::Failed, "an errored result is Failed")
            }
            other => panic!("expected the tool call cell, got {other:?}"),
        }
    }

    #[test]
    fn pasted_text_drops_carriage_returns_and_turns_newlines_into_spaces() {
        let mut detail = TraceDetailPopup::new("task-1".into());
        detail.input_push_str("line one\r\nline two\nthree");
        assert_eq!(
            detail.input(),
            "line one line two three",
            "\r is dropped and \n becomes a space"
        );
        detail.input_push_str("!");
        assert_eq!(detail.input(), "line one line two three!");
    }

    #[test]
    fn agents_list_footer_advertises_selection_keys() {
        let state = SubagentListState::new(vec![
            item_with_parent("child", Some("root")),
            item_with_parent("grandchild", Some("child")),
        ]);
        let text = rendered_list(&TraceListPopup::new(), &state, 80, 8);
        assert!(
            text.contains("↑/↓(j/k)选择"),
            "the list footer must advertise selection keys: {text}"
        );
        assert!(
            text.contains("Enter详情"),
            "the enter-detail hint survives: {text}"
        );
    }

    #[test]
    fn detail_footer_advertises_enter_and_c_for_children() {
        let state = SubagentListState::new(vec![
            item_with_parent("child", Some("root")),
            item_with_parent("grandchild", Some("child")),
        ]);
        let detail = TraceDetailPopup::new("child".into());
        let text = detail_text_at(&detail, &state, &DetailPrompt::default(), 120, 24);
        assert!(
            text.contains("Enter/1-9进入子任务"),
            "the detail footer must advertise Enter drill-down: {text}"
        );
        assert!(
            text.contains("c展开/收起子任务"),
            "the detail footer must advertise c folding: {text}"
        );
        assert!(
            text.contains("m发消息") && text.contains("k取消"),
            "the existing action hints survive: {text}"
        );
    }

    #[test]
    fn scroll_clamped_does_not_overshoot_top() {
        let mut feed = TraceFeed::new();
        for i in 0..40 {
            feed.push_fact(
                &TraceFact::AssistantText {
                    text: format!("line {i} with enough text to wrap onto its own rows"),
                },
                80,
            );
        }
        // Each push may merge into one message; make many distinct cells so the
        // trace is taller than the viewport.
        for i in 0..40 {
            feed.push_fact(
                &TraceFact::ToolCall {
                    name: "bash".into(),
                    summary: format!("cmd {i}"),
                },
                80,
            );
        }
        let max = feed.history().max_scroll_offset(80, 6);
        assert!(max > 0, "the trace must be taller than the viewport");

        // A huge up-scroll clamps to the maximum instead of running past it.
        feed.scroll_clamped(-10_000, 80, 6);
        assert_eq!(
            feed.history().scroll_offset,
            max,
            "the offset is clamped to max_scroll_offset"
        );

        // One step down immediately takes effect.
        feed.scroll_clamped(1, 80, 6);
        assert_eq!(feed.history().scroll_offset, max - 1, "down moves by one");

        // And a down-scroll past the bottom floors at zero.
        feed.scroll_clamped(10_000, 80, 6);
        assert_eq!(feed.history().scroll_offset, 0, "down floors at zero");

        // `scroll_to_top` parks at `usize::MAX`; one down-step must still clamp
        // into range and move visibly, not leave the view stuck above the top.
        feed.scroll_to_top();
        feed.scroll_clamped(1, 80, 6);
        assert_eq!(
            feed.history().scroll_offset,
            max - 1,
            "one down-step from top clamps to max then moves"
        );
    }
}
