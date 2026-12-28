# TUI 交互缺陷与接线补齐设计

- 日期：2026-12-28
- 范围：`yi-agent-rs/crates/yi-agent`（TUI 交互层、渲染层、状态接线与帮助提示）
- 前置边界：不包含模型编辑/删除/高级字段向导（后续独立卡片）、不包含 `/yolo` 与 `preserve_thinking` 扩展（后续独立卡片）、不包含已在看板合并中的 Windows TUI 清理任务。

---

## 1. 背景与目标

对 TUI 全量静态扫描发现 8 组「功能未接齐、按键提示与实现不一致、实时与回放分叉、边界状态静默失败」问题。本设计将这些缺陷归拢为一次聚焦的修复，消除用户可感知的交互断裂，同时严格保持单 crate 范围与既有测试兼容。

---

## 2. 分项设计

### 2.1 权限审批展开/折叠按键对齐
- **现状**：`tui/cell.rs` 的待审批气泡文案提示 `Ctrl+O to expand` / `Ctrl+O to collapse`，但 `tui/app/input_routing.rs` 的待审批拦截分支只认小写 `e`，`Ctrl+O` 被底部的兜底分支吞掉。
- **设计**：
  - 在 `tui/app/input_routing.rs` 的待审批按键处理中，同时将 `Ctrl+O`（`KeyCode::Char('o')` 且 `KeyModifiers::CONTROL`）与 `e`（`KeyCode::Char('e')` 且 `KeyModifiers::NONE`）路由到 `toggle_pending_permission_expanded()`。
  - 保留 `tui/cell.rs` 现有文案中的 `Ctrl+O`（维持已有单测 `cell.rs` 断言兼容），两个按键均可用。

### 2.2 BashPopup 与 ProcessPopup 滚动、跟随与列表窗口
- **现状**：
  1. `tui/bash_popup.rs` 的 `DetailPopup.scroll_locked` 初始为 `true`，`scroll_to_bottom()` 置 `true`，但 `render_detail_popup_with` 只使用 `popup.scroll` 而不读 `scroll_locked`，导致无法自动贴底跟随新输出。
  2. `tui/app/popups.rs` 处理 Bash 详情 `Down` 时以总行数 `detail_line_count(...)` 作为上界（未减去可视区高度），可滚出大段空白；且在 `scroll_locked == true` 时按 `Up` 会从旧 `popup.scroll`（往往为 0）开始减 1，视觉跳回顶部。
  3. `tui/bash_popup.rs` 与 `tui/process_popup.rs` 的列表页均未做基于选中项的视口滚动（`.scroll(...)`），长列表选中靠后项会落出可视区。
  4. `tui/bash_popup.rs` 标题/详情底栏漏提示 `Tab` 切页（`popups.rs` 已实现 `Tab` 切页）。
- **设计**：
  - 在 `tui/bash_popup.rs` 新增与 `tui/process_popup.rs::process_detail_scroll` 对齐的贴底偏移计算函数 `bash_detail_scroll(popup, total_lines, viewport_height) -> u16`：`scroll_locked` 为真时返回 `max_scroll = total_lines.saturating_sub(viewport_height)`，否则返回 `popup.scroll.min(max_scroll)`。`render_detail_popup_with` 使用该值。
  - 在 `tui/app/popups.rs` 的 Bash 详情按键处理中：
    - 计算真实视口高度 `viewport_height` 与 `max_scroll = total_lines.saturating_sub(viewport_height)`；
    - 按 `Up`（及 `PageUp` 若有）前，若 `popup.scroll_locked` 为真，先将 `popup.scroll` 锚定到 `max_scroll` 再执行上移并解除 `scroll_locked`；
    - 按 `Down`（及 `PageDown`）以 `max_scroll` 钳位，到达 `max_scroll` 时重新置 `scroll_locked = true`（与 Process 详情一致）。
  - 为 `tui/bash_popup.rs` 列表页和 `tui/process_popup.rs` 列表页分别增加选中项视口窗口计算：当选中项行号超出当前 `inner_height` 时，设置 `Paragraph::scroll((offset, 0))`，确保选中项始终可见。
  - `tui/bash_popup.rs` 列表标题与详情底栏补齐 `Tab` 切页提示。

### 2.3 `/diff` 输出真实 unified diff
- **现状**：`tui/app/daemon_ops.rs::daemon_diff_at` 只格式化 `diff.delivery_json`，丢弃了 `diff.diff: Option<String>`（daemon 已经填充，CLI 已经打印）。
- **设计**：
  - 在 `daemon_diff_at` 中，当 `diff.diff.as_deref()` 为非空字符串时，先输出 `Diff {task_id}` 与 unified diff 正文（或 `delivery_json` + unified diff 段落），确保用户能看到真实代码差异；当 `diff.diff` 为 `None` 或空白时保持原有 `delivery_json` 输出。

### 2.4 热更新保底 `focus_degraded` 与 `/config` 实时一致
- **现状**：
  1. 启动时终端拒绝 `EnableFocusChange` 会置 `config.focus_degraded = true` 并将通知条件降级为 `Always`；但运行期热更新（`TuiLiveSettings::controls_from` → `apply_live_controls` → `Notifier::configure`）不感知 `focus_degraded`，会把 `Unfocused` 写回，冲掉降级导致后续通知彻底静默。
  2. `/mcp on|off` 调用 `mcp.set_master(on)` 后未同步 `/config` 的显示；`/config` 顶部打印的 `notifications` / `notification_method` / `notification_condition` / `effective_backend` 仍是启动快照，且 `TuiLiveView` 缺少 `tui.notification_method` 与 `tui.notification_condition`。
- **设计**：
  - 在 `apply_live_controls`（或 `TuiLiveControls::with_focus_degraded(bool)`）中传入 `focus_degraded: bool`：当 `focus_degraded == true` 且配置条件为 `Condition::Unfocused` 时，强制将下发给 `Notifier::configure` 的有效条件钳位为 `Condition::Always`。
  - 在 `tui/slash.rs`：
    - `TuiLiveView` 补齐 `notification_method` 与 `notification_condition` 字段，并在 `render_live()` 中展示。
    - 为 `TuiConfigSnapshot` 提供带实时状态入参的渲染方法（如 `render_with_live(&self, model: &str, mcp_master: bool, controls: &TuiLiveControls, effective_backend: &str) -> String`，原 `render(&self, model)` 保留为调用默认快照字段的薄包装以免破坏现有测试）。
  - 在 `tui/app/slash_exec.rs` 的 `SlashCommand::Config` 分支使用实时值渲染：`mcp.master()`、当前 `controls`（热更新后的实时开关/方法/条件）与 `notifier.effective_backend()`（或对应状态），并在 `config.focus_degraded && controls.notification_condition == Condition::Unfocused`（或配置仍为 unfocused）时保留降级说明。

### 2.5 ModelWizard 保存失败时不关闭向导
- **现状**：`tui/app/popups.rs::handle_wizard_action` 在 `WizardAction::Save` 写盘失败时只向历史推入 `"保存失败: ..."` 并返回 `None`；但 `tui/app/mod.rs` 的 `model_probe` 完成分支无条件执行 `saved = true` 并清空 `self.popups.model_wizard = None`，导致用户刚填好的参数丢失且无法重试。
- **设计**：
  - 引入明确的返回类型（例如 `WizardSaveOutcome { saved: bool, command: Option<DriverControl>, error: Option<String> }`，或拆分 `save_wizard_settings` 返回 `Result<Option<DriverControl>, String>`），使调用方能够区分「保存成功但无需切换默认模型」与「写盘失败」。
  - `tui/app/mod.rs` 的 `model_probe` 分支仅在保存成功时重载 `self.models` 并关闭 `self.popups.model_wizard = None`；写盘失败时保留向导打开状态，并将错误信息反馈给向导状态（或历史分隔线 + 向导错误提示），允许用户修改后重新测试/保存或按 `Esc` 关闭。

### 2.6 旁问（Side View）4 处边界修复
1. **父审批命令模式拒绝白名单外命令后原文丢失**：
   - 现状：`tui/app/side_flow.rs::exec_approval_command` 将被拒原文 `input.insert_str(&text)`，但调用方 `route_parent_approval_key` 随后无条件切回 `Decision` 模式、`input.clear()` 并恢复 `saved_draft`，抹掉了刚保留的原文。
   - 设计：让 `exec_approval_command` 明确返回是否已执行（例如枚举 `ApprovalCommandOutcome::Executed(KeyOutcome)` / `ApprovalCommandOutcome::Rejected`）。仅在 `Executed` 时切回 `Decision` 并恢复 `saved_draft`；`Rejected` 时保持在 `Command` 模式并保留输入框中的原文，方便用户修改重发或按 `Esc` 放弃回到裁决模式。
2. **主视图 `/side` 发送 `Open` 命令失败静默**：
   - 现状：`side_flow.rs` 主视图处理 `SideInput::Open` 时使用 `let _ = commands.try_send(...)`，通道满或关闭时静默无反馈。
   - 设计：检查 `try_send` 的 `Err(TrySendError::Full(_))` 与 `Err(TrySendError::Closed(_))`，向主历史写入明确的提示分隔线（与同文件 `send_side_command` 的报错文案风格一致），并在发送失败且刚新建 `entry_id` 时避免残留无效状态。
3. **旁问态打开 `Ctrl+P` runtime 弹窗时粘贴泄漏**：
   - 现状：`tui/app/mod.rs` 的 `Event::Paste` 分支在 `self.side.in_side()` 时直接调用 `handle_side_paste`，未检查 `self.popups.runtime_popup.blocks_text_input()`。
   - 设计：在调用 `handle_side_paste` 前检查 `self.popups.runtime_popup.blocks_text_input()`；若为真，吞掉粘贴事件不写入旁问草稿（与主视图 `handle_paste` 行为对齐）。
4. **旁问 `Ctrl+U` 硬编码 `80×24` 尺寸**：
   - 现状：`side_flow.rs::handle_side_key` 处理 `Ctrl+U` 时写死 `side.history.max_scroll_offset(80, 24)`。
   - 设计：将当前帧的真实 `history_width: u16`、`history_height: u16`（来自 `frame.history_width` / `frame.history_height`，或经 `side.history.text_width(...)` 计算后的宽度）传入 `handle_side_key`，替换硬编码的 `(80, 24)`。

### 2.7 实时历史、回放一致性与状态栏补齐
1. **`Cancelled` 时收尾开放的 `ToolCall`**：
   - 现状：`tui/history.rs::push_event` 收到 `AgentEvent::Cancelled` 时只压入 `Separator("Interrupted")`，开放中的 `ToolCall` 仍停留在 `CallState::Running`（黄色圆点）且没有结果行；而落盘回放（`tui/replay.rs`）会为其渲染一条 `ToolResult { result_text: "中断", is_error: false }`。
   - 设计：`push_event(AgentEvent::Cancelled, ...)` 在压入 `Separator("Interrupted")` 之前，扫描当前未闭合的 `Running` 工具卡（已有 `ToolCall` 但尚无对应 `ToolResult` 的 `id`），保持与回放一致：为其追加 `HistoryCell::ToolResult { id, result_text: "中断".to_string(), is_error: false, expanded: false }`，同时避免把已完成的历史工具卡误改。
2. **`ThinkingBlock`（redacted / omitted）实时与回放一致**：
   - 现状：`tui/history.rs` 完全忽略 `AgentEvent::ThinkingBlock { .. }`；`tui/replay.rs` 遇到 `Item::Thinking { redacted: true, .. }` 或空文本直接 `continue`，导致加密或省略的思考块在实时与回放中均不可见。
   - 设计：
     - 定义统一占位文案常量（例如 `"（思考内容已加密或省略）"`）。
     - 实时路径（`tui/history.rs`）：收到 `AgentEvent::ThinkingBlock { text, token }` 时，若 `text.is_empty()`（覆盖 `ThinkingToken::Redacted(_)` 与 `display:"omitted"`）且尾部不存在紧邻的已累积 `Reasoning` 内容（避免与明文 `ReasoningDelta` 重复），压入一条折叠态 `HistoryCell::Reasoning { text: REDACTED_THINKING_PLACEHOLDER.to_string(), expanded: false }`。若 `text` 非空，明文增量已由 `ReasoningDelta` 写入；若此前未收到 `ReasoningDelta`（即尾部不是 `Reasoning`），则补写一条折叠态 `HistoryCell::Reasoning { text, expanded: false }`。
     - 回放路径（`tui/replay.rs`）：遇到 `Item::Thinking { text, redacted, .. }` 时，当 `*redacted` 为真或 `text.is_empty()` 时，同样压入 `HistoryCell::Reasoning { text: REDACTED_THINKING_PLACEHOLDER.to_string(), expanded: false }`，使实时与回放形态完全一致。
3. **`/compact` 缺少 pending 占位行时不静默丢弃**：
   - 现状：`tui/history.rs::replace_pending_compaction` 反向查找 `"正在压缩对话..."` 失败后直接 `return`，若占位行已被历史上限裁掉或由非 `/compact` 路径触发，压缩结果会完全丢失。
   - 设计：找不到 `"正在压缩对话..."` 时，直接 `self.cells.push(HistoryCell::Separator { label: Some(label) })`。
4. **`PersistentBadge::Sleeping` 展示秒数与原因**：
   - 现状：`tui/statusbar.rs::PersistentBadge::Sleeping { seconds, reason }` 存了字段，但 `label()` 固定返回 `"∞ Sleeping"`。
   - 设计：将 `PersistentBadge::label(&self)` 改为返回 `Cow<'static, str>`（或 `String`）：
     - `Persistent` → `"∞ Persistent"`
     - `Sleeping { seconds, reason: None }` → `format!("∞ Sleeping {seconds}s")`
     - `Sleeping { seconds, reason: Some(r) }`（去首尾空白非空时）→ `format!("∞ Sleeping {seconds}s · {short_reason}")`，其中 `short_reason` 按字符/显示宽度截断至合理上限（如 24 列并附 `…`）以防撑爆状态栏。

### 2.8 帮助文档、命令用法与弹窗底栏提示对齐
1. **定向 `/help <隐藏命令>` 识别 `unavailable_reason()`**：
   - 现状：`tui/slash.rs::help_text_with_flag` 对 `SlashCommand::from_name(name)` 直接打印用法，未检查 `command.unavailable_reason()`，导致 `/help approve`、`/help budget` 等被展示为可用命令。
   - 设计：当 `command.unavailable_reason()` 返回 `Some(reason)` 时，定向 `/help <name>` 返回明确提示（如 `"/{name} 当前不可用：{reason}"`）。
2. **命令目录用法补齐**：
   - `control_commands.rs`：`Cancel` 的 usage 从 `"<task-id> [--recursive]"` 补齐为 `"<task-id> [--recursive] [--confirm <token>]"`。
   - `tui/slash.rs`：`/effort` 的 `argument_usage()` 与 `parse_effort_args` 错误提示补齐 `status`（如 `"[status|...|default]"`）。
3. **弹窗底栏快捷键提示对齐**：
   - `tui/trace.rs`（Agents 列表 footer）：补齐 `↑/↓(j/k) 选择`。
   - `tui/trace.rs`（Agents 详情 footer）：补齐 `Enter`（进入选中子任务）与 `c`（复制/清空或实际已实现动作，按 `popups.rs:1127-1175` 核实真实按键含义后逐字对齐）。
   - `tui/kanban_popup.rs`：
     - 详情 footer 补齐 `PgUp/PgDn`；
     - Board 在线 footer 补齐 `R` / `a`（按 `kanban_popup.rs:311-312` 真实行为文案对齐）；
     - loading 状态（`snapshot == None`）移除当前不可用的 `m 合并`、`t 开关`，只保留加载态可用键（如 `r 刷新  Tab 切页  q 关闭`）。

---

## 3. 验证策略

- 每个子项均遵循 TDD：先补写或调整对应单元测试（`yi-agent` crate 内单元/集成测试），验证红灯后再实现并跑绿。
- 回归检查：在 `yi-agent-rs/` 下依次执行 `just test-crate yi-agent`、`cargo fmt --all`、`just ci-fast` 与 `just ci`，确保零新增 warning、零回归。
- 文档同步：完成后按 `CLAUDE.md` 规范检查是否需要更新 `docs/project-management/yi-agent-tui.md`。
