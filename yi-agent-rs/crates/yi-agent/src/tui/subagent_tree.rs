//! Pure state presentation and parent-child-grandchild tree builder for TUI subagents.
//!
//! Everything here is IO-free: the daemon snapshot arrives already flattened,
//! and this module turns it into the two things the UI needs — one truth table
//! for what a task state looks like, and one flattened, ordered tree of the
//! tasks that should be visible right now.
//!
//! The builder is defensive beyond what the backend currently guarantees. The
//! runtime hard-caps delegation at `Root -> Child -> Leaf`, but a snapshot can
//! still contain a self-reference, a cycle, or an orphan whose parent was
//! pruned; none of those may hang the renderer or list a task twice.

// The exports below are consumed by `trace.rs` and `app.rs` in later tasks of
// this feature. This crate is a binary, so `pub` alone would still be flagged
// as dead code until those call sites land.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use ratatui::style::Color;
use yi_agent_core::subagent::SubagentRole;

use super::theme::TuiTheme;

/// The semantic color role a state maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateTone {
    /// Work is in progress right now.
    Active,
    /// Work is waiting on something (resource, permission, children) or paused.
    Warn,
    /// Terminal and successful.
    Success,
    /// Terminal and unsuccessful.
    Danger,
    /// Not started, unknown, or deliberately quiet.
    Muted,
}

/// What one daemon task state looks like in every surface of the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskStatePresentation {
    pub label: &'static str,
    pub icon: &'static str,
    pub tone: StateTone,
    pub is_active: bool,
    pub is_terminal: bool,
}

/// The single state presentation table. List rows, the detail header, `/agents`
/// output and the status bar all read this; no other branch may decide what a
/// state is called or whether it counts as active.
pub fn task_state_presentation(state: &str) -> TaskStatePresentation {
    let (label, icon, tone, is_active, is_terminal) = match state {
        "queued" => ("排队中", "○", StateTone::Muted, true, false),
        "running" => ("运行中", "●", StateTone::Active, true, false),
        "waiting_for_resource" => ("等待资源", "●", StateTone::Warn, true, false),
        "waiting_for_permission" => ("等待授权", "●", StateTone::Warn, true, false),
        "waiting_for_children" => ("等待子任务", "●", StateTone::Warn, true, false),
        "paused" => ("已暂停", "‖", StateTone::Warn, false, false),
        "completed" => ("已完成", "✓", StateTone::Success, false, true),
        "completed_no_changes" => ("无变更", "✓", StateTone::Success, false, true),
        "failed" => ("失败", "✗", StateTone::Danger, false, true),
        "cancelled" => ("已取消", "—", StateTone::Danger, false, true),
        "timed_out" => ("超时", "✗", StateTone::Danger, false, true),
        "budget_exhausted" => ("预算耗尽", "✗", StateTone::Danger, false, true),
        "stalled" => ("停滞", "✗", StateTone::Danger, false, true),
        "blocked" => ("阻塞", "✗", StateTone::Danger, false, true),
        "recovery_required" => ("需恢复", "✗", StateTone::Danger, false, true),
        _ => ("未知状态", "—", StateTone::Muted, false, false),
    };
    TaskStatePresentation {
        label,
        icon,
        tone,
        is_active,
        is_terminal,
    }
}

/// Resolve a tone to a theme slot.
///
/// The mapping mirrors the pre-existing `trace::state_color_with` so the two
/// agree while both exist: in-flight states use `warn` (the theme documents
/// that slot as "in progress / advisory"), success uses `success`, failures and
/// cancellations use `danger`, and everything unknown or quiet uses `fg_faint`.
/// `Active` and `Warn` therefore share a color on purpose — shape and label are
/// what distinguish "running" from "waiting".
pub fn state_color_for(tone: StateTone, theme: TuiTheme) -> Color {
    match tone {
        StateTone::Active | StateTone::Warn => theme.warn,
        StateTone::Success => theme.success,
        StateTone::Danger => theme.danger,
        StateTone::Muted => theme.fg_faint,
    }
}

/// Token usage a task has accumulated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubagentUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

impl SubagentUsage {
    /// What the list shows as a task's usage. Cache reads are reported
    /// separately in the detail header, not folded into the headline number.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Compact token rendering for narrow rows: `999`, `1.5k`, `8.1k`, `1.2M`.
///
/// One decimal place, truncated rather than rounded, so a value never reads
/// larger than it is and the same input always renders identically.
pub fn format_tokens_compact(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens < 1_000_000 {
        let whole = tokens / 1_000;
        let tenths = (tokens % 1_000) / 100;
        return if tenths == 0 {
            format!("{whole}k")
        } else {
            format!("{whole}.{tenths}k")
        };
    }
    let whole = tokens / 1_000_000;
    let tenths = (tokens % 1_000_000) / 100_000;
    if tenths == 0 {
        format!("{whole}M")
    } else {
        format!("{whole}.{tenths}M")
    }
}

/// The `[Role]` badge label, capitalized like the desktop app.
pub fn format_role_badge(role: Option<SubagentRole>) -> Option<&'static str> {
    role.map(|role| match role {
        SubagentRole::Explore => "Explore",
        SubagentRole::Plan => "Plan",
        SubagentRole::Coding => "Coding",
        SubagentRole::Review => "Review",
        SubagentRole::Chore => "Chore",
    })
}

/// The first eight characters of a task id, for the identifier that trails a
/// row. Char-boundary safe, so a non-ASCII id truncates instead of panicking.
pub fn short_task_id(task_id: &str) -> &str {
    match task_id.char_indices().nth(8) {
        Some((end, _)) => &task_id[..end],
        None => task_id,
    }
}

/// How many children and grandchildren can still make progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubagentActivitySummary {
    pub active_children: usize,
    pub active_grandchildren: usize,
}

impl SubagentActivitySummary {
    pub fn total(&self) -> usize {
        self.active_children + self.active_grandchildren
    }
}

/// The slice of a task summary the tree builder needs.
///
/// Kept as a trait so the builder is unit-testable with a three-field struct
/// and later reused directly by the real `SubagentListItem`.
pub trait TreeNodeSource {
    fn task_id(&self) -> &str;
    fn parent_task_id(&self) -> Option<&str>;
    fn state(&self) -> &str;
}

/// One node of the flattened visible tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentTreeNode {
    /// Index into the slice the tree was built from.
    pub item_index: usize,
    pub task_id: String,
    pub depth: usize,
    pub is_last_sibling: bool,
    /// One flag per ancestor level: `true` when that ancestor has a further
    /// visible sibling below it, so its guide column must keep drawing `│`.
    pub ancestor_guides: Vec<bool>,
    /// Direct children visible under this node.
    pub child_count: usize,
    /// Direct children that are themselves still active.
    pub active_child_count: usize,
    pub collapsed: bool,
}

/// Build the flattened visible tree from a flat snapshot.
///
/// Rules, in order:
/// 1. Duplicate `task_id`s are dropped, first occurrence winning.
/// 2. A node whose parent is the root (or absent, itself, or missing from the
///    snapshot) is a top-level node; everyone else hangs under their parent.
/// 3. Depth-first, input order preserved, with a visited set so a cycle can
///    neither loop forever nor list a task twice.
/// 4. `active_only` keeps a node when it or any descendant is active, so a live
///    grandchild never loses its parent row.
/// 5. A collapsed node keeps its row but hides its children.
pub fn build_subagent_tree<T: TreeNodeSource>(
    items: &[T],
    root_task_id: Option<&str>,
    collapsed: &HashSet<String>,
    active_only: bool,
) -> Vec<SubagentTreeNode> {
    // Pass 1: dedupe, first occurrence wins.
    let mut id_to_index: HashMap<&str, usize> = HashMap::new();
    let mut unique: Vec<usize> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let id = item.task_id();
        if id_to_index.contains_key(id) {
            continue;
        }
        id_to_index.insert(id, index);
        unique.push(index);
    }

    // Pass 2: classify each node as a root or as a child of a present parent.
    let mut children_by_parent: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for &index in &unique {
        let item = &items[index];
        let id = item.task_id();
        match item.parent_task_id() {
            Some(parent) if parent != id && Some(parent) != root_task_id => {
                match id_to_index.get(parent) {
                    Some(&parent_index) => children_by_parent
                        .entry(parent_index)
                        .or_default()
                        .push(index),
                    // Orphan: its parent is not in the snapshot, so promote it.
                    None => roots.push(index),
                }
            }
            _ => roots.push(index),
        }
    }

    // Pre-compute "self or any descendant is active", cycle-safe.
    let active_by_index = subtree_active_map(&unique, items, &children_by_parent);

    let mut emit = Emit {
        items,
        children: &children_by_parent,
        collapsed,
        active_only,
        active: &active_by_index,
        visited: HashSet::new(),
        out: Vec::new(),
    };

    let visible_roots: Vec<usize> = roots
        .iter()
        .copied()
        .filter(|&index| !active_only || emit.is_active(index))
        .collect();
    let last_root = visible_roots.len().saturating_sub(1);
    for (position, &index) in visible_roots.iter().enumerate() {
        emit.walk(index, 0, position == last_root, &[]);
    }

    // Pure cycles are unreachable from any root; adopt each unvisited node in
    // input order as its own root so every distinct task is still listed once.
    for &index in &unique {
        if emit.visited.contains(&index) {
            continue;
        }
        if active_only && !emit.is_active(index) {
            continue;
        }
        emit.walk(index, 0, true, &[]);
    }

    emit.out
}

/// Count active direct children and active deeper descendants.
///
/// Built on the same tree as everything else so a task hidden behind
/// `active_only` cannot inflate the number the status bar shows.
pub fn summarize_activity<T: TreeNodeSource>(
    items: &[T],
    root_task_id: Option<&str>,
) -> SubagentActivitySummary {
    let nodes = build_subagent_tree(items, root_task_id, &HashSet::new(), false);
    let mut summary = SubagentActivitySummary::default();
    for node in nodes {
        if !task_state_presentation(items[node.item_index].state()).is_active {
            continue;
        }
        if node.depth == 0 {
            summary.active_children += 1;
        } else {
            summary.active_grandchildren += 1;
        }
    }
    summary
}

/// The guide-and-marker prefix of a node's main row.
///
/// Depth zero starts at the left edge; deeper rows draw one `│ `/`  ` column
/// per displayed ancestor above their parent, then `├─` or `└─`.
pub fn tree_prefix(depth: usize, is_last_sibling: bool, ancestor_guides: &[bool]) -> String {
    if depth == 0 {
        return String::new();
    }
    let mut prefix = String::new();
    // Index 0 is the undisplayed root's perspective; the visible guide columns
    // start one level below it.
    for &has_more_siblings in ancestor_guides.iter().skip(1) {
        prefix.push_str(if has_more_siblings { "│ " } else { "  " });
    }
    prefix.push_str(if is_last_sibling { "└─" } else { "├─" });
    prefix
}

/// The prefix of a node's second row, aligning its text under the main row's.
///
/// A top-level row with children starts its subline with `│ ` so the branch
/// visibly continues into the rows below it; a leaf gets plain padding.
pub fn subline_prefix(
    depth: usize,
    is_last_sibling: bool,
    ancestor_guides: &[bool],
    has_visible_children: bool,
) -> String {
    if depth == 0 {
        return if has_visible_children { "│ " } else { "  " }.to_string();
    }
    let mut prefix = String::new();
    for &has_more_siblings in ancestor_guides.iter().skip(1) {
        prefix.push_str(if has_more_siblings { "│ " } else { "  " });
    }
    prefix.push_str(if is_last_sibling { "  " } else { "│ " });
    if has_visible_children {
        prefix.push_str("│ ");
    }
    prefix
}

/// Memoized "is this node or anything below it active", cycle safe.
fn subtree_active_map<T: TreeNodeSource>(
    unique: &[usize],
    items: &[T],
    children: &HashMap<usize, Vec<usize>>,
) -> HashMap<usize, bool> {
    fn recurse<T: TreeNodeSource>(
        index: usize,
        items: &[T],
        children: &HashMap<usize, Vec<usize>>,
        memo: &mut HashMap<usize, bool>,
        visiting: &mut HashSet<usize>,
    ) -> bool {
        if let Some(active) = memo.get(&index) {
            return *active;
        }
        // A node already on the recursion path contributes nothing here; its
        // real answer is being computed by the outer call.
        if !visiting.insert(index) {
            return false;
        }
        let mut active = task_state_presentation(items[index].state()).is_active;
        if !active && let Some(kids) = children.get(&index) {
            for &kid in kids {
                if recurse(kid, items, children, memo, visiting) {
                    active = true;
                    break;
                }
            }
        }
        visiting.remove(&index);
        memo.insert(index, active);
        active
    }

    let mut memo = HashMap::new();
    let mut visiting = HashSet::new();
    for &index in unique {
        recurse(index, items, children, &mut memo, &mut visiting);
    }
    memo
}

struct Emit<'a, T> {
    items: &'a [T],
    children: &'a HashMap<usize, Vec<usize>>,
    collapsed: &'a HashSet<String>,
    active_only: bool,
    active: &'a HashMap<usize, bool>,
    visited: HashSet<usize>,
    out: Vec<SubagentTreeNode>,
}

impl<T: TreeNodeSource> Emit<'_, T> {
    fn is_active(&self, index: usize) -> bool {
        self.active.get(&index).copied().unwrap_or(false)
    }

    fn visible_children(&self, index: usize) -> Vec<usize> {
        self.children
            .get(&index)
            .map(|kids| {
                kids.iter()
                    .copied()
                    .filter(|&kid| !self.active_only || self.is_active(kid))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn mark_subtree_visited(&mut self, index: usize) {
        let kids = self.visible_children(index);
        for kid in kids {
            if self.visited.insert(kid) {
                self.mark_subtree_visited(kid);
            }
        }
    }

    fn walk(&mut self, index: usize, depth: usize, is_last_sibling: bool, guides: &[bool]) {
        if !self.visited.insert(index) {
            return;
        }
        let kids = self.visible_children(index);
        let child_count = kids.len();
        let active_child_count = kids
            .iter()
            .filter(|&&kid| task_state_presentation(self.items[kid].state()).is_active)
            .count();
        let collapsed = child_count > 0 && self.collapsed.contains(self.items[index].task_id());
        self.out.push(SubagentTreeNode {
            item_index: index,
            task_id: self.items[index].task_id().to_string(),
            depth,
            is_last_sibling,
            ancestor_guides: guides.to_vec(),
            child_count,
            active_child_count,
            collapsed,
        });
        if collapsed {
            // The subtree is hidden by intent, not unreachable. Mark it as
            // visited so the cycle-safety sweep below does not re-adopt these
            // tasks as extra top-level roots.
            self.mark_subtree_visited(index);
            return;
        }
        let mut child_guides = guides.to_vec();
        child_guides.push(!is_last_sibling);
        let last_position = kids.len().saturating_sub(1);
        for (position, &kid) in kids.iter().enumerate() {
            self.walk(kid, depth + 1, position == last_position, &child_guides);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestItem {
        id: &'static str,
        parent: Option<&'static str>,
        state: &'static str,
    }

    impl TestItem {
        fn new(id: &'static str, parent: Option<&'static str>, state: &'static str) -> Self {
            Self { id, parent, state }
        }
    }

    impl TreeNodeSource for TestItem {
        fn task_id(&self) -> &str {
            self.id
        }

        fn parent_task_id(&self) -> Option<&str> {
            self.parent
        }

        fn state(&self) -> &str {
            self.state
        }
    }

    fn ids(nodes: &[SubagentTreeNode]) -> Vec<&str> {
        nodes.iter().map(|node| node.task_id.as_str()).collect()
    }

    #[test]
    fn the_state_table_covers_every_known_state_and_the_fallback() {
        use StateTone::*;
        let cases = [
            ("queued", "排队中", "○", Muted, true, false),
            ("running", "运行中", "●", Active, true, false),
            ("waiting_for_resource", "等待资源", "●", Warn, true, false),
            ("waiting_for_permission", "等待授权", "●", Warn, true, false),
            ("waiting_for_children", "等待子任务", "●", Warn, true, false),
            ("paused", "已暂停", "‖", Warn, false, false),
            ("completed", "已完成", "✓", Success, false, true),
            ("completed_no_changes", "无变更", "✓", Success, false, true),
            ("failed", "失败", "✗", Danger, false, true),
            ("cancelled", "已取消", "—", Danger, false, true),
            ("timed_out", "超时", "✗", Danger, false, true),
            ("budget_exhausted", "预算耗尽", "✗", Danger, false, true),
            ("stalled", "停滞", "✗", Danger, false, true),
            ("blocked", "阻塞", "✗", Danger, false, true),
            ("recovery_required", "需恢复", "✗", Danger, false, true),
        ];
        for (state, label, icon, tone, is_active, is_terminal) in cases {
            let presentation = task_state_presentation(state);
            assert_eq!(
                (
                    presentation.label,
                    presentation.icon,
                    presentation.tone,
                    presentation.is_active,
                    presentation.is_terminal,
                ),
                (label, icon, tone, is_active, is_terminal),
                "state {state}"
            );
        }
        let unknown = task_state_presentation("no_such_state");
        assert_eq!(
            (
                unknown.label,
                unknown.icon,
                unknown.tone,
                unknown.is_active,
                unknown.is_terminal,
            ),
            ("未知状态", "—", Muted, false, false)
        );
    }

    #[test]
    fn tone_to_color_agrees_with_the_existing_state_colors() {
        for theme in [TuiTheme::DARK, TuiTheme::LIGHT] {
            assert_eq!(state_color_for(StateTone::Active, theme), theme.warn);
            assert_eq!(state_color_for(StateTone::Warn, theme), theme.warn);
            assert_eq!(state_color_for(StateTone::Success, theme), theme.success);
            assert_eq!(state_color_for(StateTone::Danger, theme), theme.danger);
            assert_eq!(state_color_for(StateTone::Muted, theme), theme.fg_faint);
            // The reference mapping this replaced.
            assert_eq!(
                state_color_for(task_state_presentation("running").tone, theme),
                theme.warn
            );
            assert_eq!(
                state_color_for(task_state_presentation("completed").tone, theme),
                theme.success
            );
            assert_eq!(
                state_color_for(task_state_presentation("failed").tone, theme),
                theme.danger
            );
            assert_eq!(
                state_color_for(task_state_presentation("unknown").tone, theme),
                theme.fg_faint
            );
        }
    }

    #[test]
    fn tokens_and_ids_render_compactly() {
        assert_eq!(format_tokens_compact(0), "0");
        assert_eq!(format_tokens_compact(999), "999");
        assert_eq!(format_tokens_compact(1_000), "1k");
        assert_eq!(format_tokens_compact(1_500), "1.5k");
        assert_eq!(format_tokens_compact(8_100), "8.1k");
        assert_eq!(format_tokens_compact(999_999), "999.9k");
        assert_eq!(format_tokens_compact(1_000_000), "1M");
        assert_eq!(format_tokens_compact(1_200_000), "1.2M");

        assert_eq!(format_role_badge(None), None);
        assert_eq!(
            format_role_badge(Some(SubagentRole::Coding)),
            Some("Coding")
        );
        assert_eq!(
            format_role_badge(Some(SubagentRole::Explore)),
            Some("Explore")
        );

        assert_eq!(short_task_id("0123456789abcdef"), "01234567");
        assert_eq!(short_task_id("short"), "short");
        assert_eq!(short_task_id(""), "");
    }

    #[test]
    fn usage_sums_input_and_output_without_overflow() {
        let usage = SubagentUsage {
            input_tokens: 1_200,
            output_tokens: 300,
            cache_read_tokens: 99_999,
        };
        assert_eq!(usage.total_tokens(), 1_500);
        let saturated = SubagentUsage {
            input_tokens: u64::MAX,
            output_tokens: 1,
            cache_read_tokens: 0,
        };
        assert_eq!(saturated.total_tokens(), u64::MAX);
    }

    #[test]
    fn children_and_grandchildren_nest_in_input_order_with_guides() {
        let items = vec![
            TestItem::new("a", Some("root"), "running"),
            TestItem::new("b", Some("root"), "completed"),
            TestItem::new("g1", Some("a"), "running"),
            TestItem::new("g2", Some("a"), "completed"),
            TestItem::new("g3", Some("b"), "running"),
        ];
        let nodes = build_subagent_tree(&items, Some("root"), &HashSet::new(), false);
        assert_eq!(ids(&nodes), vec!["a", "g1", "g2", "b", "g3"]);
        assert_eq!(nodes[0].depth, 0);
        assert!(!nodes[0].is_last_sibling);
        assert_eq!(nodes[0].child_count, 2);
        assert_eq!(nodes[0].active_child_count, 1);
        assert!(nodes[0].ancestor_guides.is_empty());

        assert_eq!((nodes[1].depth, nodes[1].is_last_sibling), (1, false));
        assert_eq!((nodes[2].depth, nodes[2].is_last_sibling), (1, true));
        assert_eq!(
            nodes[2].ancestor_guides,
            vec![true],
            "a has a sibling below"
        );
        assert_eq!((nodes[3].depth, nodes[3].is_last_sibling), (0, true));
        assert_eq!((nodes[4].depth, nodes[4].is_last_sibling), (1, true));
        assert_eq!(nodes[4].ancestor_guides, vec![false], "b is the last root");

        assert_eq!(tree_prefix(0, false, &[]), "");
        assert_eq!(tree_prefix(1, false, &[true]), "├─");
        assert_eq!(tree_prefix(1, true, &[false]), "└─");
        assert_eq!(subline_prefix(0, false, &[], true), "│ ");
        assert_eq!(subline_prefix(0, true, &[], false), "  ");
        assert_eq!(subline_prefix(1, false, &[true], false), "│ ");
        assert_eq!(subline_prefix(1, true, &[false], false), "  ");
        assert_eq!(subline_prefix(1, false, &[true], true), "│ │ ");
    }

    #[test]
    fn duplicate_ids_keep_the_first_occurrence() {
        let items = vec![
            TestItem::new("a", Some("root"), "running"),
            TestItem::new("a", Some("root"), "completed"),
        ];
        let nodes = build_subagent_tree(&items, Some("root"), &HashSet::new(), false);
        assert_eq!(ids(&nodes), vec!["a"]);
        assert_eq!(nodes[0].item_index, 0, "first occurrence wins");
    }

    #[test]
    fn orphans_self_references_and_root_children_are_promoted_to_top_level() {
        let items = vec![
            TestItem::new("orphan", Some("missing"), "running"),
            TestItem::new("self", Some("self"), "running"),
            TestItem::new("direct", Some("root"), "running"),
            TestItem::new("under_orphan", Some("orphan"), "running"),
        ];
        let nodes = build_subagent_tree(&items, Some("root"), &HashSet::new(), false);
        assert_eq!(
            ids(&nodes),
            vec!["orphan", "under_orphan", "self", "direct"]
        );
        assert_eq!(nodes[0].depth, 0);
        assert_eq!(nodes[1].depth, 1, "a child of a promoted orphan nests");
        assert_eq!(nodes[2].depth, 0);
        assert_eq!(nodes[3].depth, 0);
    }

    #[test]
    fn a_cycle_terminates_and_lists_each_task_once() {
        let items = vec![
            TestItem::new("a", Some("b"), "running"),
            TestItem::new("b", Some("a"), "running"),
            TestItem::new("c", Some("root"), "running"),
        ];
        let nodes = build_subagent_tree(&items, Some("root"), &HashSet::new(), false);
        assert_eq!(nodes.len(), 3);
        let mut listed = ids(&nodes);
        listed.sort_unstable();
        assert_eq!(listed, vec!["a", "b", "c"], "nothing lost, nothing doubled");

        // A longer cycle with an active member must also terminate.
        let cycle = vec![
            TestItem::new("x", Some("z"), "running"),
            TestItem::new("y", Some("x"), "completed"),
            TestItem::new("z", Some("y"), "running"),
        ];
        let nodes = build_subagent_tree(&cycle, None, &HashSet::new(), false);
        assert_eq!(nodes.len(), 3);
        let mut listed = ids(&nodes);
        listed.sort_unstable();
        assert_eq!(listed, vec!["x", "y", "z"]);
    }

    #[test]
    fn collapsing_a_parent_hides_its_grandchildren_and_counts_them() {
        let items = vec![
            TestItem::new("a", Some("root"), "running"),
            TestItem::new("b", Some("root"), "completed"),
            TestItem::new("g1", Some("a"), "running"),
            TestItem::new("g2", Some("a"), "completed"),
        ];
        let collapsed = HashSet::from(["a".to_string()]);
        let nodes = build_subagent_tree(&items, Some("root"), &collapsed, false);
        assert_eq!(ids(&nodes), vec!["a", "b"]);
        assert!(nodes[0].collapsed);
        assert_eq!(nodes[0].child_count, 2);
        assert_eq!(nodes[0].active_child_count, 1);
        assert!(!nodes[1].collapsed, "a leaf has nothing to collapse");

        // Collapsing a childless task is a no-op.
        let nodes = build_subagent_tree(
            &items,
            Some("root"),
            &HashSet::from(["b".to_string()]),
            false,
        );
        assert_eq!(ids(&nodes), vec!["a", "g1", "g2", "b"]);
        assert!(!nodes[3].collapsed);
    }

    #[test]
    fn active_only_keeps_the_parent_path_of_a_live_grandchild() {
        let items = vec![
            TestItem::new("a", Some("root"), "completed"),
            TestItem::new("b", Some("root"), "completed"),
            TestItem::new("g1", Some("a"), "running"),
            TestItem::new("g2", Some("a"), "completed"),
            TestItem::new("g3", Some("b"), "completed"),
        ];
        let nodes = build_subagent_tree(&items, Some("root"), &HashSet::new(), true);
        assert_eq!(ids(&nodes), vec!["a", "g1"]);
        assert_eq!(nodes[0].depth, 0);
        assert!(nodes[0].is_last_sibling, "only one visible root remains");
        assert_eq!(nodes[1].depth, 1, "the live grandchild keeps its parent");
        assert_eq!(nodes[1].is_last_sibling, true);
        assert_eq!(
            nodes[0].child_count, 1,
            "counts describe the visible subtree"
        );
    }

    #[test]
    fn summarize_counts_active_children_and_grandchildren() {
        let items = vec![
            TestItem::new("a", Some("root"), "running"),
            TestItem::new("b", Some("root"), "completed"),
            TestItem::new("g1", Some("a"), "running"),
            TestItem::new("g2", Some("a"), "waiting_for_permission"),
            TestItem::new("g3", Some("b"), "completed"),
        ];
        let summary = summarize_activity(&items, Some("root"));
        assert_eq!(summary.active_children, 1);
        assert_eq!(summary.active_grandchildren, 2);
        assert_eq!(summary.total(), 3);

        let quiet = vec![TestItem::new("a", Some("root"), "completed")];
        assert_eq!(summarize_activity(&quiet, Some("root")), Default::default());
    }
}
