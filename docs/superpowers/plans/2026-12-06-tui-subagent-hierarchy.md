# TUI Subagent 层级可视化与交互体验优化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 TUI 的 `Ctrl+P` Agents 页签、详情页、`/agents` 命令与主界面状态栏建立完整的「子 -> 孙」树形层级可视化，同时修复既有 trace socket 路径错误、脚注裁剪、多孙任务不可达、同步阻塞等交互痛点。

**Architecture:** 将纯函数逻辑（唯一状态表、父子孙树构建、折叠/筛选、活跃统计）沉淀到独立的 `subagent_tree.rs`；在 `trace.rs` 实现树形列表视口渲染与动态布局详情页（面包屑、下级子任务条、动态脚注、ToolResult 状态回填）；在 `app.rs` 中用后台 tokio task 轮询 `ListTaskSummaries` 并异步执行发消息/取消预览/确认取消，主循环非阻塞消费并同步更新状态栏与 `Ctrl+P` 智能落点。

**Tech Stack:** Rust, ratatui, crossterm, tokio, `unicode-width`, `yi-agent-store` IPC (`ListTaskSummaries`, `ReadTaskTrace`, `SubscribeTrace`, `PreviewCancel`, `ConfirmCancel`, `SendUserMessage`), `yi-agent-core` (`SubagentRole`, `TraceFact`).

## Global Constraints

- 严禁改动 daemon IPC 协议与 `yi-agent-store` 数据库 schema；本计划仅消费 `IpcTaskSummary`、`CancelPreview` 等已有字段。
- 唯一状态呈现表为全 TUI 单一真值源：列表、详情、状态栏、`/agents` 全部读取 `task_state_presentation(state)`，不得另写终态或着色分支。
- 后端任务树硬上限为 `Root -> Child -> Leaf`（两层子级），渲染层仍需自带自引用与环防御，保证不死循环且每项最多出现一次。
- 不在渲染主线程同步调用慢 IPC（`SendUserMessage`、`PreviewCancel`、`ConfirmCancel`、周期性 `ListTaskSummaries`）；统一走后台 tokio task + 非阻塞 channel。
- 每次提交前须在 `yi-agent-rs/` 下执行 `cargo fmt --all`，最终合并前须 `just ci` 全绿；并同步更新 `docs/project-management/yi-agent-tui.md` 与 `docs/project-management/README.md`。
- Commit message 使用 conventional commits，不写 `Co-Authored-By`。

---

## File Map

| 文件 | 职责 |
|---|---|
| `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs` (Create) | 唯一状态呈现表 `TaskStatePresentation`、`SubagentUsage`、纯函数任务树构建器 `build_subagent_tree`（含折叠、仅看进行中筛选、环/孤儿防御）、活跃子/孙统计 `SubagentActivitySummary`、token 与角色格式化工具 |
| `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` (Modify) | 导出 `pub mod subagent_tree;` |
| `yi-agent-rs/crates/yi-agent/src/tui/trace.rs` (Modify) | 扩展 `SubagentListItem` / `SubagentListState`；移除单变体 `TracePopup`；重写 `TraceListPopup`（按 `selected_task_id` 追踪、视口滚动、折叠集合、筛选开关）与两行紧凑树渲染；重写 `TraceDetailPopup` 与 `render_subagent_detail_with`（面包屑、实时头、可折叠下级子任务条、动态高度脚注、取消预览影响范围、`ToolResult` 回填 `ToolCall`、不越界滚动） |
| `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs` (Modify) | 接收 `SubagentActivitySummary`，在有活跃子/孙任务时渲染 `● 子agent N` / `● 子agent N(含M孙)` |
| `yi-agent-rs/crates/yi-agent/src/tui/app.rs` (Modify) | 修复 `sync_trace_streams` 使用 `runtime_socket_for(workdir)` + 退避重试并前移同步时机；接入 `IpcTaskSummary` 全字段；新增后台快照轮询器与异步动作执行器；完善 `handle_agents_key`（`1-9` 钻取、`c` 折叠子任务条、`r` 切换递归取消、`f` 筛选、`Space`/`←`/`→` 折叠、`j`/`k` 移动、`PageUp`/`PageDown` 按视口翻页）；接入 `Event::Paste` 与 `handle_mouse` Agents 分支；升级 `/agents` 树形输出与 `Ctrl+P` 智能落点 |
| `docs/project-management/yi-agent-tui.md` & `docs/project-management/README.md` (Modify) | 登记本次完成的 TUI subagent 层级可视化与交互项 |

---

### Task 1: 纯函数状态表与任务树构建器（`subagent_tree.rs`）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs:1-24`

**Interfaces:**
- Consumes: `yi_agent_core::subagent::SubagentRole`, `crate::tui::theme::TuiTheme`, `crate::tui::trace::{SubagentListItem, SubagentListState}` (将在 Task 2 对齐扩展字段；本 Task 先以最小 trait/struct 定义并在 `subagent_tree.rs` 内声明 `SubagentUsage`、`TaskStatePresentation`、`StateTone`、`SubagentTreeNode`、`SubagentActivitySummary`、`TreeInputItem` 或直接供 `trace.rs` 复用)
- Produces:
  - `pub enum StateTone { Active, Warn, Success, Danger, Muted }`
  - `pub struct TaskStatePresentation { pub label: &'static str, pub icon: &'static str, pub tone: StateTone, pub is_active: bool, pub is_terminal: bool }`
  - `pub fn task_state_presentation(state: &str) -> TaskStatePresentation`
  - `pub fn state_color_for(tone: StateTone, theme: TuiTheme) -> Color`
  - `pub struct SubagentUsage { pub input_tokens: u64, pub output_tokens: u64, pub cache_read_tokens: u64 }` with `pub fn total_tokens(&self) -> u64`
  - `pub fn format_tokens_compact(tokens: u64) -> String`
  - `pub fn format_role_badge(role: Option<SubagentRole>) -> Option<&'static str>`
  - `pub fn short_task_id(task_id: &str) -> &str`
  - `pub struct SubagentActivitySummary { pub active_children: usize, pub active_grandchildren: usize }` with `pub fn total(&self) -> usize`
  - `pub struct SubagentTreeNode { pub item_index: usize, pub task_id: String, pub depth: usize, pub is_last_sibling: bool, pub ancestor_guides: Vec<bool>, pub child_count: usize, pub active_child_count: usize, pub collapsed: bool }`
  - `pub fn build_subagent_tree<T: TreeNodeSource>(items: &[T], root_task_id: Option<&str>, collapsed: &HashSet<String>, active_only: bool) -> Vec<SubagentTreeNode>`
  - `pub fn summarize_activity<T: TreeNodeSource>(items: &[T], root_task_id: Option<&str>) -> SubagentActivitySummary`
  - `pub fn tree_prefix(depth: usize, is_last_sibling: bool, ancestor_guides: &[bool]) -> String`
  - `pub fn subline_prefix(depth: usize, is_last_sibling: bool, ancestor_guides: &[bool], has_visible_children: bool) -> String`

- [ ] **Step 1: 在 `mod.rs` 注册 `pub mod subagent_tree;` 并创建 `subagent_tree.rs`（含完整失败测试）**

在 `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` 按字母序插入 `pub mod subagent_tree;`。

创建 `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs`，先写接口骨架与完整单元测试（状态表全 15 种 + 未知、子/孙层级与引导线、同级顺序、孤儿提升、自引用与环防死循环、折叠与计数、仅看进行中保留父路径、活跃子/孙统计）：

```rust
//! Pure state presentation and parent-child-grandchild tree builder for TUI subagents.

use std::collections::{HashMap, HashSet};

use ratatui::style::Color;
use yi_agent_core::subagent::SubagentRole;

use super::theme::TuiTheme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateTone {
    Active,
    Warn,
    Success,
    Danger,
    Muted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskStatePresentation {
    pub label: &'static str,
    pub icon: &'static str,
    pub tone: StateTone,
    pub is_active: bool,
    pub is_terminal: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubagentUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

impl SubagentUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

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

pub trait TreeNodeSource {
    fn task_id(&self) -> &str;
    fn parent_task_id(&self) -> Option<&str>;
    fn state(&self) -> &str;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentTreeNode {
    pub item_index: usize,
    pub task_id: String,
    pub depth: usize,
    pub is_last_sibling: bool,
    pub ancestor_guides: Vec<bool>,
    pub child_count: usize,
    pub active_child_count: usize,
    pub collapsed: bool,
}
```

- [ ] **Step 2: 实现所有纯函数**

核心实现要点：
1. `task_state_presentation(state)`:
   - `"queued"` => `("排队中", "○", Muted, true, false)`
   - `"running"` => `("运行中", "●", Active, true, false)`
   - `"waiting_for_resource"` => `("等待资源", "●", Warn, true, false)`
   - `"waiting_for_permission"` => `("等待授权", "●", Warn, true, false)`
   - `"waiting_for_children"` => `("等待子任务", "●", Warn, true, false)`
   - `"paused"` => `("已暂停", "‖", Warn, false, false)`
   - `"completed"` => `("已完成", "✓", Success, false, true)`
   - `"completed_no_changes"` => `("无变更", "✓", Success, false, true)`
   - `"failed"` => `("失败", "✗", Danger, false, true)`
   - `"cancelled"` => `("已取消", "—", Danger, false, true)`
   - `"timed_out"` => `("超时", "✗", Danger, false, true)`
   - `"budget_exhausted"` => `("预算耗尽", "✗", Danger, false, true)`
   - `"stalled"` => `("停滞", "✗", Danger, false, true)`
   - `"blocked"` => `("阻塞", "✗", Danger, false, true)`
   - `"recovery_required"` => `("需恢复", "✗", Danger, false, true)`
   - 其它未知状态 => `("未知状态", "—", Muted, false, false)`（渲染层对未知状态可优先显示原始 `state`）
2. `build_subagent_tree`:
   - 第一遍按输入顺序去重（首次出现的 `task_id` 胜出），建 `id_to_index: HashMap<&str, usize>`。
   - 第二遍归类 `children_by_parent: HashMap<usize, Vec<usize>>` 与 `roots: Vec<usize>`：若 `parent_task_id` 等于 `root_task_id`、等于自身（自引用）、或不在 `id_to_index` 中（孤儿），则归入 `roots`；否则挂在父节点下。
   - 环防御：DFS 携带 `visited: HashSet<usize>`；全部 `roots` 走完后，若还有未访问节点（纯环），按原顺序将未访问节点作为兜底 root 补跑，确保每条不重复任务恰好被考虑一次。
   - 筛选：预计算 `subtree_has_active(idx)`（记忆化 + 环防御）；当 `active_only == true` 时，过滤掉 `!subtree_has_active(idx)` 的节点，且 `is_last_sibling` 基于**过滤后的同级列表**计算，确保 `└─` 落在该组最后一个可见兄弟上。
   - 折叠：当 `collapsed.contains(task_id)` 且 `child_count > 0` 时，不再下钻其子节点。
3. `tree_prefix` / `subline_prefix`:
   - `depth == 0` => `tree_prefix` 为 `""`；`subline_prefix` 为 `if has_visible_children { "│ " } else { "  " }`。
   - `depth >= 1` => 按 `ancestor_guides`（跳过第 0 层）拼接 `"│ "` 或 `"  "`，再加 `if is_last_sibling { "└─" } else { "├─" }`；`subline_prefix` 末尾对应 `"  "` 或 `"│ "`，若自身还有可见子节点再加 `"│ "`。
4. `summarize_activity`:
   - 基于同样的 `build_subagent_tree(items, root_task_id, &HashSet::new(), false)`，统计 `depth == 0 && is_active` 为 `active_children`，`depth >= 1 && is_active` 为 `active_grandchildren`。

- [ ] **Step 3: 运行单元测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::subagent_tree`
Expected: 全部测试 PASS。

- [ ] **Step 4: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/src/tui/mod.rs yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs
git commit -m "feat(tui): add subagent state presentation table and tree builder"
```

---

### Task 2: 扩展 `SubagentListItem`、移除 `TracePopup` 冗余包装、实现树形列表与视口滚动（`trace.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/trace.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（同步更新 `SubagentListItem` 构造与 `TracePopup` 移除引起的编译点）

**Interfaces:**
- Consumes: Task 1 中 `subagent_tree` 的全部导出函数与类型。
- Produces:
  - `SubagentListItem` 新增 `subagent_role: Option<SubagentRole>`, `model: Option<String>`, `usage: SubagentUsage`，并实现 `TreeNodeSource`
  - `SubagentListState` 新增 `root_task_id: Option<String>`, `fetch_error: Option<String>`，提供 `with_root(items, root_task_id)`, `from_error(err)`, `total_tokens()`, `active_count()`
  - 移除 `enum TracePopup`
  - `TraceListPopup`:
    - `selected_task_id: Option<String>`
    - `scroll_top: usize`
    - `collapsed: HashSet<String>`
    - `active_only: bool`
    - 方法：`visible_nodes(&self, state: &SubagentListState) -> Vec<SubagentTreeNode>`, `reconcile(&mut self, state: &SubagentListState)`, `move_up(&mut self, state: &SubagentListState)`, `move_down(&mut self, state: &SubagentListState)`, `toggle_collapse(&mut self, state: &SubagentListState)`, `collapse_selected(&mut self, state: &SubagentListState)`, `expand_selected(&mut self, state: &SubagentListState)`, `toggle_active_only(&mut self, state: &SubagentListState)`, `selected_id<'a>(&self, state: &'a SubagentListState) -> Option<&'a str>`
  - `render_subagent_list_with(popup: &TraceListPopup, children: &SubagentListState, area: Rect, theme: TuiTheme) -> Paragraph<'static>`

- [ ] **Step 1: 在 `trace.rs` 编写针对新树形列表、折叠、筛选、视口滚动、错误态区分的单元测试**

关键测试用例：
1. `renders_parent_and_grandchild_with_tree_guides`：验证子任务与两个孙任务分别渲染出 `├─` 与 `└─`、角色徽标、objective、右对齐 token。
2. `collapsing_parent_hides_grandchildren_and_moves_selection_to_parent`：折叠后孙任务不可见，主行显示 `(含 2 个孙任务，1 进行中) [▸]`，若原选中孙任务则回退到父节点。
3. `active_only_keeps_parent_path_and_auto_resets_when_empty`：开启 `active_only` 时保留有活跃孙任务的父路径；当全部任务变为终态后 `reconcile` 自动关闭 `active_only`。
4. `list_viewport_scrolls_to_keep_selected_item_visible`：在 `height = 8`（仅容 3 个 2 行节点）下选中第 5 项，渲染结果必须包含第 5 项且不包含第 1 项。
5. `fetch_error_is_distinguished_from_empty_list`：`SubagentListState::from_error("socket refused")` 渲染明确错误文案而非「暂无子 agent」。
6. `selection_sticks_to_task_id_across_snapshot_refresh`：快照新增前置兄弟节点后，`selected_task_id` 仍锁定原任务。

- [ ] **Step 2: 实现 `SubagentListItem`/`SubagentListState`/`TraceListPopup` 与 `render_subagent_list_with`**

渲染细节：
- 边框顶标题：`子 agent · 全部 {total} · 进行中 {active}` +（`total_tokens > 0` 时）` · 总计 {fmt}` +（`active > 0` 时）` [f 仅看进行中]` / ` [f 显示全部]` +（需要滚动时）` ({sel_idx+1}/{visible_len})`。
- 边框底标题：`Enter 详情 · Space/←→ 折叠 · f 筛选 · Tab 切页签 · Esc 关闭`（宽度不足时用 `truncate_to_width` 截断）。
- 每个可见节点 2 行：
  - 主行：选中标记 `> ` / `  ` + `tree_prefix` + `{icon} ` + 可选 `[{role}] ` + `objective_or_short_id` + 可选折叠提示 + 右对齐 `tokens`（不足宽时截断中间标题，保留前缀与 token）。
  - 副行：`"  "` + `subline_prefix` + 副文本（活跃且有 `last_step` 显示 `{label} · {last_step}`；`completed` 省略状态词；`completed_no_changes` 显示 `无变更`；其余显示 `{label}` 或未知原值）+ 可选 ` · {model}` + ` · {short_id}`，超宽按 `unicode_width` 截断。
- 视口计算：`inner_height = area.height.saturating_sub(2) as usize`，`items_per_page = (inner_height / 2).max(1)`；根据选中项下标计算渲染窗口 `[start..end]`（不修改 `&TraceListPopup`，保证 render 纯函数，同时 `TraceListPopup` 自身可维护 `scroll_top` 供鼠标滚动）。

- [ ] **Step 3: 同步更新 `app.rs` 中 `TracePopup` 移除与 `SubagentListItem` 新字段映射**

在 `app.rs` 中：
- `subagent_children_at` 改为直接透传 `task.objective`、`task.last_step`（终态置 `None`）、`task.subagent_role`、`task.model`、`SubagentUsage { input_tokens: task.usage.input_tokens, output_tokens: task.usage.output_tokens, cache_read_tokens: task.usage.cache_read_tokens }`，并用 `SubagentListState::with_root(..., Some(root.task_id))`；连接失败返回 `SubagentListState::from_error(...)`。
- 移除 `TracePopup::Detail(...)` 包装，改为直接 `Option<TraceDetailPopup>`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::trace`
Expected: 全部 PASS。

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/src/tui/trace.rs yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): render subagent list as collapsible parent-grandchild tree"
```

---

### Task 3: 升级 `TraceDetailPopup` 渲染与轨迹交互（面包屑、下级子任务条、动态脚注、取消预览详情、ToolResult 回填）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/trace.rs`

**Interfaces:**
- Consumes: `subagent_tree::*`, `HistoryState`, `HistoryView`, `crate::tui::wrap::truncate_to_width`.
- Produces:
  - `pub struct CancelPreviewInfo { pub token: String, pub recursive: bool, pub affected_tasks: usize, pub unmerged_deliveries: usize }`
  - `pub struct DetailPrompt<'a> { pub composing: bool, pub cancel_preview: Option<&'a CancelPreviewInfo>, pub busy_label: Option<&'a str>, pub status: Option<&'a str> }`
  - `TraceDetailPopup`:
    - `stack(&self) -> &[String]`
    - `children_expanded: Option<bool>`（`None` 表示自动：`<= 3` 展开、`> 3` 折叠；`push`/`pop` 时重置为 `None`）
    - `toggle_children_expanded(&mut self, child_count: usize)`
    - `is_children_expanded(&self, child_count: usize) -> bool`
    - `input_push_str(&mut self, text: &str)`（供粘贴使用，过滤 `\r` 并将 `\n` 转为空格）
  - `TraceFeed`:
    - `scroll_clamped(&mut self, delta: isize, viewport_width: u16, viewport_height: u16)`（向上滚动钳制到 `history.max_scroll_offset(viewport_width, viewport_height)`，不再过冲）
    - `push_fact` 在收到 `TraceFact::ToolResult` 时回填最近一条同名 `CallState::Running` 的 `ToolCall` 为 `CallState::Done` / `CallState::Error`
  - `render_subagent_detail_with(...)` 使用动态高度布局（顶部 4 行 + 可选下级子任务条 + `Min(3)` 轨迹 + 动态高度脚注）

- [ ] **Step 1: 在 `trace.rs` 编写详情页单元测试**

关键测试用例：
1. `detail_header_renders_breadcrumb_and_truncates_left_when_narrow`：栈为 `[child, grandchild]` 时标题含 `全部 / <child> / <grandchild>`，窄屏下左侧省略但末尾当前任务名保留。
2. `detail_footer_never_clips_action_hints_even_with_status`：同时有 `status` 与多个下级子任务时，`m 发消息`、`k 取消` 与 `status` 全部出现在渲染缓冲中。
3. `detail_children_bar_auto_expands_up_to_three_and_collapses_above_three`：3 个孙任务默认展开显示 `[1]`..`[3]`；4 个孙任务默认折叠并提示 `按 c 展开`，调用 `toggle_children_expanded` 后展开。
4. `detail_cancel_preview_shows_affected_count_and_recursive_toggle`：`CancelPreviewInfo { affected_tasks: 3, unmerged_deliveries: 1, recursive: true, .. }` 渲染出受影响任务数、未合并交付数与 `r 切换递归`。
5. `tool_result_backfills_previous_running_tool_call_state`：先推 `ToolCall("bash")` 再推 `ToolResult("bash", is_error: false)`，原 `ToolCall` 状态变为 `CallState::Done`；`is_error: true` 变为 `CallState::Error`。
6. `scroll_clamped_does_not_overshoot_top`：连续大步向上滚动后，`scroll_offset` 不超过 `max_scroll_offset`，向下滚 1 步立刻生效。

- [ ] **Step 2: 实现上述详情页数据结构、滚动钳制、ToolResult 回填与动态布局渲染**

布局细节：
- 面包屑构造：`build_breadcrumb(detail.stack(), children, max_width)`：第一段固定 `"全部"`，后续每段取对应任务的 `objective`（截断至 20 宽）或 `short_task_id`，用 `" / "` 拼接；总宽超限时从左侧裁掉早期段并用 `"… / "` 替代。
- 下级子任务条高度：无子任务时高度为 0（不占空间）；有子任务且折叠时高度为 3（边框 + 1 行提示）；展开时高度为 `targets.len().min(5) as u16 + 2`（超过 5 个时最后一行显示 `… 共 N 个下级子任务`），若终端总高不足则自动降级折叠，保证轨迹区至少保留 3 行。
- 底部动作栏高度：`footer_lines.len() as u16 + 2`，动态传入 `Layout::default().constraints(...)`。

- [ ] **Step 3: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::trace`
Expected: 全部 PASS。

- [ ] **Step 4: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/src/tui/trace.rs
git commit -m "feat(tui): upgrade subagent detail layout, breadcrumbs, and trace state"
```

---

### Task 4: 修复 `sync_trace_streams` socket 接线 + 后台快照轮询与异步动作通道（`app.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes: `crate::runtime_socket_for`, `yi_agent_store::ipc::{ListTaskSummaries, PreviewCancel, ConfirmCancel, SendUserMessage}`, Task 2 & Task 3 中的 `SubagentListState`, `TraceDetailPopup`, `CancelPreviewInfo`, `TraceStreams`.
- Produces:
  - `struct SubagentPollerHandle`：持有 `popup_open: Arc<AtomicBool>`、`stop: Arc<AtomicBool>`、`rx: mpsc::Receiver<SubagentListState>`，仅在 `current_attached_root()` 存在且 tokio runtime 可用时启动后台 task（弹窗打开 500ms、关闭 1.5s）。
  - `enum TraceActionOutcome { MessageSent(Result<String, String>), CancelPreviewReady { task_id: String, recursive: bool, result: Result<CancelPreviewInfo, String> }, CancelConfirmed { task_id: String, result: Result<String, String> } }`
  - `sync_trace_streams` 改为调用 `crate::runtime_socket_for(workdir)` 解析真实 `.sock` 路径再构造 `IpcTraceSource`（带 2s 退避重试，不再每帧失败 syscall）；并将 `sync_trace_streams` 调用前移到 `render_runtime_popup` 之前，消除首帧闪烁。
  - `AgentsPopup` 消费 `TraceActionOutcome` channel，发消息/预览取消/确认取消全部后台异步执行并展示 `busy_label`。

- [ ] **Step 1: 在 `app.rs` 编写针对 `sync_trace_streams` socket 路径解析与异步动作回包处理的单元测试**

关键测试用例：
1. `sync_trace_streams_uses_resolved_socket_instead_of_workdir`：使用自定义构造器或 `IpcTraceSource` 路径检查，验证传入的是解析后的 `.sock` 路径（不是 `workdir` 目录本身），且打开详情后快照行立即可读。
2. `stale_action_outcome_for_previous_task_is_ignored`：用户在预览请求在途时切换到了别的任务，旧任务的 `CancelPreviewReady` 回包不会污染当前任务的确认状态。
3. `apply_snapshot_update_preserves_selected_task_id_and_refreshes_detail_header`：后台推送新快照后，`AgentsPopup.children` 同步更新，列表选中项仍指向原 `task_id`。

- [ ] **Step 2: 实现 `SubagentPollerHandle`、异步动作派发与 `sync_trace_streams` 修复**

要点：
- `preview_cancel_info_at(socket, task_id, recursive) -> Result<CancelPreviewInfo, String>` 完整保留 `confirmation_token`、`task_ids.len()`、`unmerged_deliveries.len()`。
- 后台任务使用 `tokio::task::spawn_blocking` 执行同步 Unix socket IPC（`yi_agent_store::ipc::send_request` 是阻塞 socket IO），绝不阻塞 tokio worker 线程，也不阻塞 TUI 渲染循环。
- 在 `run_tui` 退出前将 `poller.stop.store(true, Ordering::Relaxed)` 干净收尾。

- [ ] **Step 3: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::app::tests`
Expected: 新增与既有测试全部 PASS。

- [ ] **Step 4: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "fix(tui): resolve daemon socket for trace stream and move subagent IPC off UI thread"
```

---

### Task 5: 完善 `AgentsPopup` 键盘/鼠标/粘贴交互（`app.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes: Task 2 `TraceListPopup` 方法、Task 3 `TraceDetailPopup` 方法与 `CancelPreviewInfo`、Task 4 异步动作派发。
- Produces:
  - 更新 `handle_agents_key`：
    - **列表态**：`Up`/`k`、`Down`/`j`、`Space`（切换折叠）、`Left`（收起）、`Right`（展开）、`f`（切换仅看进行中）、`Enter`（进入详情）、`Esc`/`q`（关闭）。
    - **详情态**：
      - 取消确认态：`y`/`Y` 触发 `ConfirmCancel`（带当前 `recursive` 与 `token`）；`r`/`R` 切换 `recursive` 并重新发起 `PreviewCancel`；其它键取消确认。
      - 发消息态：`Enter` 异步发送、`Esc` 放弃、`Backspace` 退格、`Char(ch)` 仅当 `modifiers.is_empty() || modifiers == KeyModifiers::SHIFT` 时写入。
      - 浏览态：`1`-`9` 直接钻入对应索引的 `drill_targets`；`Enter` 在 `targets.len() == 1` 时直接钻入、多个时提示按数字键、`0` 个时提示无下级子任务；`c` 切换下级子任务条展开/折叠；`m` 发消息；`k` 发起 `PreviewCancel(recursive = false)`；`Up`/`Down` 滚 1 行；`PageUp`/`PageDown` 按轨迹区视口高度滚动（使用 `scroll_clamped`）；`g`/`G` 首尾；`Esc`/`q` 逐级 `pop()`。
  - 更新 `Event::Paste` 分支：当 `RuntimePopup::Agents(agents)` 处于 `agents.composing == true` 且存在 `agents.detail` 时，调用 `detail.input_push_str(&text)`。
  - 更新 `handle_mouse`：补齐 `RuntimePopup::Agents` 分支——详情态滚轮调用 `detail.feed_mut().scroll_clamped(...)`，列表态滚轮调用 `move_up`/`move_down`，不再穿透滚动背景主转录。

- [ ] **Step 1: 在 `app.rs` 编写交互单元测试**

关键测试用例：
1. `agents_detail_number_keys_drill_into_specific_grandchild`：2 个孙任务时按 `2` 进入第 2 个孙任务，`Esc` 返回子任务，再 `Esc` 返回列表。
2. `agents_detail_cancel_r_toggles_recursive_preview`：在取消确认态按 `r` 生成 `recursive: true` 的 `PreviewCancel` 动作，再按 `y` 生成携带新 token 的 `ConfirmCancel`。
3. `agents_detail_paste_inserts_into_compose_input`：处于发消息态时 `Event::Paste("hello\nworld")` 写入详情输入框而非主输入框。
4. `agents_mouse_wheel_scrolls_popup_instead_of_main_history`：打开 Agents 列表或详情后滚轮事件只改变弹窗位置，主转录 `history.scroll_offset` 保持不变。
5. `agents_detail_page_up_down_scrolls_by_viewport_height`：`PageUp`/`PageDown` 按视口高度移动而非 1 行。

- [ ] **Step 2: 实现上述按键、粘贴与鼠标路由**

注意：在 `handle_runtime_popup_key` 中，当 `Agents` 处于 `composing` 或 `cancel_preview.is_some()` 时，拦截 `Tab` 不切换 RuntimePopup 页签，防止用户在打字或确认取消时误切走。

- [ ] **Step 3: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::app::tests`
Expected: 全部 PASS。

- [ ] **Step 4: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): add digit drill-down, recursive cancel toggle, paste, and mouse scroll for subagents"
```

---

### Task 6: `/agents` 树形输出、状态栏活跃子/孙计数、`Ctrl+P` 智能落点与文档更新

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`
- Modify: `docs/project-management/yi-agent-tui.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: `subagent_tree::{build_subagent_tree, format_role_badge, format_tokens_compact, short_task_id, summarize_activity, task_state_presentation, tree_prefix, SubagentActivitySummary}`.
- Produces:
  - `statusbar.rs`：`render_status_bar*` 接收 `subagent_activity: SubagentActivitySummary`（保留旧签名薄包装以兼容既有单测），在有活跃任务时渲染 `● 子agent N`（含孙任务时 `● 子agent N(含M孙)`），无活跃时隐藏。
  - `app.rs`：`format_agents_summary` 改用 `build_subagent_tree` 输出带 `├─`/`└─`/`│` 的缩进树，展示图标、角色、objective/短 id、token 与当前步骤；`--all` 按 root 分组。
  - `app.rs`：`choose_initial_runtime_tab(bash_count, process_count, subagent_count) -> RuntimeTab`：无 bash 且无 process 但有 subagent 时默认落 `RuntimeTab::Agents`。

- [ ] **Step 1: 编写状态栏、`/agents` 树输出与 `Ctrl+P` 智能落点单元测试**

关键测试用例：
1. `statusbar_shows_active_subagent_and_grandchild_count`：`(2, 0)` 显示 `● 子agent 2`；`(1, 2)` 显示 `● 子agent 3(含2孙)`；`(0, 0)` 不出现 `子agent`。
2. `format_agents_summary_renders_tree_hierarchy`：验证 `/agents` 输出包含父节点与 `├─`/`└─` 缩进的孙节点、角色、objective 与 token。
3. `ctrl_p_lands_on_agents_tab_when_only_subagents_exist`：验证 `choose_initial_runtime_tab(0, 0, 2) == RuntimeTab::Agents`，`choose_initial_runtime_tab(1, 0, 2) == RuntimeTab::BashTasks`，`choose_initial_runtime_tab(0, 1, 2) == RuntimeTab::Processes`。

- [ ] **Step 2: 实现状态栏分段、`/agents` 树形输出与 `Ctrl+P` 智能落点**

- [ ] **Step 3: 更新项目进度文档**

在 `docs/project-management/yi-agent-tui.md` 中更新 subagent 观察页签条目（补齐层级树、字段透传、交互优化的可验证代码位置），并同步 `docs/project-management/README.md` 计数。

- [ ] **Step 4: 全量校验与提交**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
确认 `just ci` 24 项门禁全绿后提交：
```bash
git add yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs yi-agent-rs/crates/yi-agent/src/tui/app.rs docs/project-management/yi-agent-tui.md docs/project-management/README.md
git commit -m "feat(tui): add subagent tree /agents output, status bar indicator, and smart Ctrl+P landing"
```
