# TUI 交互缺陷与接线补齐 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 TUI 中 8 组交互缺陷、接线遗漏与实时/回放不一致问题，所有改动聚焦在 `yi-agent-rs/crates/yi-agent` 内，并通过完整单测与 `just ci` 验证。

**Architecture:** 全部修复均在现有 TUI 模块边界内完成，不引入新 crate、不改动跨进程协议。通过把热更新状态/真实尺寸/保存结果显式传递到既有纯函数和渲染函数，使每项行为都能用无终端单元测试直接锁定。

**Tech Stack:** Rust (`yi-agent` crate), `ratatui`, `crossterm`, `cargo nextest`, `just ci-fast` / `just ci`.

**Spec:** `docs/superpowers/specs/2026-12-28-tui-interaction-and-wiring-fixes-design.md`

---

### Task 1: 权限审批展开/折叠支持 `Ctrl+O` 与 `e`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`

- [ ] **Step 1: Write failing test for `Ctrl+O` toggling pending permission details**

在 `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` 中找到现有 `e` 键切换待审批展开的测试（`toggle_pending_permission_expanded` 附近，约 L9937-9977），新增一条测试：在待审批状态下发送 `KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)`，断言待审批气泡从折叠切换为展开，再按一次切换回折叠；同时确保现有 `e` 键测试不受影响。

- [ ] **Step 2: Run test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(permission)'
```
Expected: 新增的 `Ctrl+O` 测试 FAIL（当前 `Ctrl+O` 被待审批分支末尾拦截吞掉）。

- [ ] **Step 3: Wire `Ctrl+O` in `input_routing.rs`**

在 `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs` 待审批按键匹配分支（约 L470）中，将：
```rust
KeyCode::Char('e') if key.modifiers == KeyModifiers::NONE => {
    history.toggle_pending_permission_expanded();
    return KeyOutcome::None;
}
```
扩展为同时匹配 `Ctrl+O`：
```rust
KeyCode::Char('e') if key.modifiers == KeyModifiers::NONE => {
    history.toggle_pending_permission_expanded();
    return KeyOutcome::None;
}
KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => {
    history.toggle_pending_permission_expanded();
    return KeyOutcome::None;
}
```
（确认 `tui/cell.rs` 中已包含 `Ctrl+O` 提示，不破坏现有 `cell.rs` 单测断言。）

- [ ] **Step 4: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(permission)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "fix(tui): support Ctrl+O to toggle pending permission details"
```

---

### Task 2: BashPopup 与 ProcessPopup 滚动、贴底跟随与列表窗口

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`

- [ ] **Step 1: Read exact scroll/render helpers in `bash_popup.rs`, `process_popup.rs`, and `popups.rs`**

打开并核对：
- `tui/bash_popup.rs`: `DetailPopup`、`render_list_popup_with`、`render_detail_popup_with`、`detail_line_count`
- `tui/process_popup.rs`: `render_process_list_popup_with`、`process_detail_scroll`、`render_process_detail_popup_with`
- `tui/app/popups.rs`: Bash 详情的 `Up`/`Down`/`PageUp`/`PageDown`/`g`/`G` 分支（约 L1875-1925）

- [ ] **Step 2: Write failing unit tests for bash detail auto-follow, bounded Down, Up-from-bottom, list viewport scroll, and Tab hint**

在 `tui/bash_popup.rs` 和 `tui/process_popup.rs`（以及 `tui/app/popups.rs` 或 `tui/app/tests.rs`）的 `#[cfg(test)]` 模块中添加测试：
1. `bash_detail_scroll` 在 `scroll_locked == true` 且 `total_lines > viewport_height` 时返回 `total_lines - viewport_height`（渲染输出包含最底部行而非顶部行）。
2. Bash 详情在 `scroll_locked == true` 时按 `Up`，`scroll` 从 `max_scroll` 减 1 而不是跳回 0；按 `Down` 不会超过 `max_scroll`（`total_lines.saturating_sub(viewport_height)`），且到达 `max_scroll` 时重新锁定 `scroll_locked = true`。
3. Bash 列表与 Process 列表在条目数大于可视区高度且选中最后一项时，渲染缓冲区中能看到该选中项。
4. Bash 弹窗列表标题与详情底栏均包含 `Tab` 提示。

- [ ] **Step 3: Run targeted tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(bash_popup) | test(process_popup)'
```
Expected: 新增测试 FAIL。

- [ ] **Step 4: Implement scroll & viewport fixes**

1. 在 `tui/bash_popup.rs` 新增 `pub(crate) fn bash_detail_scroll(popup: &DetailPopup, total_lines: usize, viewport_height: u16) -> u16`：
   ```rust
   pub(crate) fn bash_detail_scroll(
       popup: &DetailPopup,
       total_lines: usize,
       viewport_height: u16,
   ) -> u16 {
       let max_scroll = total_lines
           .saturating_sub(usize::from(viewport_height))
           .min(usize::from(u16::MAX)) as u16;
       if popup.scroll_locked {
           max_scroll
       } else {
           popup.scroll.min(max_scroll)
       }
   }
   ```
   在 `render_detail_popup_with` 中用 `bash_detail_scroll(popup, lines.len(), inner.height)` 替代直接使用 `popup.scroll`。
2. 在 `tui/app/popups.rs` 的 Bash 详情按键处理中计算 `viewport_height` 和 `max_scroll = total_lines.saturating_sub(usize::from(viewport_height))`：
   - `Up` / `PageUp`：若 `popup.scroll_locked` 为真，先置 `popup.scroll = max_scroll.min(usize::from(u16::MAX)) as u16`，再上移并置 `popup.scroll_locked = false`。
   - `Down` / `PageDown`：上限传 `max_scroll`，若滚动后 `usize::from(popup.scroll) >= max_scroll` 则置 `popup.scroll_locked = true`。
3. 在 `tui/bash_popup.rs` 与 `tui/process_popup.rs` 的列表渲染函数中，计算选中项所在行偏移 `selected_row` 与视口高度 `inner_height`，当 `selected_row >= inner_height` 时应用 `.scroll(((selected_row + 1 - inner_height) as u16, 0))`（如每个条目占多行则按真实行范围计算）。
4. 在 `tui/bash_popup.rs` 列表标题与详情底栏补齐 `Tab` 切页提示。

- [ ] **Step 5: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(bash_popup) | test(process_popup)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs
git commit -m "fix(tui): fix bash/process popup scroll, auto-follow, and list viewport"
```

---

### Task 3: `/diff` 输出真实 unified diff

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/daemon_ops.rs`

- [ ] **Step 1: Write failing test for `daemon_diff_at` rendering unified diff**

检查 `tui/app/daemon_ops.rs` 里的 `daemon_diff_at` 及现有单测。在测试模块中构造一个含非空 `diff: Some("--- a/foo.rs\n+++ b/foo.rs\n+hello".into())` 的 `IpcTaskDiff`（或通过辅助格式化函数 `format_task_diff(task_id, &diff)`），断言输出包含 unified diff 正文；再测 `diff: None` 与 `diff: Some("   ".into())` 时仅输出 `Diff {task_id}` 与 `delivery_json`。

- [ ] **Step 2: Run test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(daemon_diff)'
```
Expected: FAIL。

- [ ] **Step 3: Implement `format_task_diff` and wire it in `daemon_diff_at`**

在 `yi-agent-rs/crates/yi-agent/src/tui/app/daemon_ops.rs` 抽出纯函数：
```rust
fn format_task_diff(task_id: &str, diff: &yi_agent_store::ipc::IpcTaskDiff) -> String {
    let mut out = format!("Diff {task_id}\n{}", diff.delivery_json);
    if let Some(patch) = diff.diff.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("\n\n");
        out.push_str(patch);
    }
    out
}
```
在 `daemon_diff_at` 中返回 `Ok(format_task_diff(task_id, &diff))`。

- [ ] **Step 4: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(daemon_diff)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/daemon_ops.rs
git commit -m "fix(tui): include unified diff body in /diff output"
```

---

### Task 4: 热更新保底 `focus_degraded` 与 `/config` 实时状态一致

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/state.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/slash_exec.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/notify/mod.rs`（仅当 `Notifier` 尚未暴露读取 `effective_backend` 的只读 getter 时）

- [ ] **Step 1: Read `apply_live_controls` call sites and `Notifier` backend getter**

检查：
- `tui/app/mod.rs` 中所有调用 `apply_live_controls` 的地方（约 L1296-1304）
- `tui/notify/mod.rs` 是否已有读取当前有效 backend 名称的方法（若无则加只读 getter）
- `tui/app/slash_exec.rs` 中 `SlashCommand::Config` 分支的入参（确认如何拿到 `controls` 与 `notifier`）

- [ ] **Step 2: Write failing tests for `focus_degraded` clamp & live `/config`**

1. 在 `tui/app/state.rs`（或 `tui/app/tests.rs`）新增测试：当 `focus_degraded == true` 时，热更新传入 `notification_condition = Condition::Unfocused`，`apply_live_controls` 必须将下发给 `Notifier` 的有效条件保持为 `Condition::Always`（不冲掉降级）。
2. 在 `tui/slash.rs` 新增测试：
   - `TuiLiveView` 与 `render_live()` 输出包含 `tui.notification_method` 和 `tui.notification_condition`；
   - `TuiConfigSnapshot::render_with_live(...)` 使用实时传入的 `mcp_master`、实时 `controls` 与 `effective_backend`，与启动快照不同时显示实时值。
3. 在 `tui/app/tests.rs` 新增集成测试：执行 `/mcp off` 后再执行 `/config`，断言输出包含 `mcp master: off`。

- [ ] **Step 3: Run tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(live_controls) | test(config)'
```
Expected: 新增测试 FAIL。

- [ ] **Step 4: Implement `focus_degraded` preservation and live `/config` rendering**

1. 修改 `apply_live_controls` 增加 `focus_degraded: bool` 参数（或在调用前计算 `effective_condition`）：
   ```rust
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
   ```
   更新 `tui/app/mod.rs` 调用处传入 `self.env.config.focus_degraded`。
2. 在 `tui/slash.rs`：
   - 为 `TuiLiveView` 新增 `notification_method: Option<serde_json::Value>` 与 `notification_condition: Option<serde_json::Value>`，在 `view()` 填充并在 `render_live()` 展示。
   - 新增 `TuiConfigSnapshot::render_with_live(&self, model: &str, mcp_master: bool, controls: &TuiLiveControls, effective_backend: &str) -> String`，原 `render(&self, model)` 保持向后兼容。
3. 在 `tui/app/slash_exec.rs` 的 `SlashCommand::Config` 分支使用 `config.render_with_live(current_model, mcp.master(), controls, effective_backend)`，并在 `config.focus_degraded && controls.notification_condition == Condition::Unfocused` 时追加降级提示行。

- [ ] **Step 5: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(live_controls) | test(config)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/state.rs yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs yi-agent-rs/crates/yi-agent/src/tui/slash.rs yi-agent-rs/crates/yi-agent/src/tui/app/slash_exec.rs yi-agent-rs/crates/yi-agent/src/tui/notify/mod.rs yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "fix(tui): preserve focus_degraded on hot-reload and show live state in /config"
```

---

### Task 5: ModelWizard 保存失败时不关闭向导

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs`（如需在向导内展示写盘失败错误文案）

- [ ] **Step 1: Inspect `WizardAction::Save` handling and `ModelWizard` error display**

阅读 `tui/app/popups.rs:348-430`、`tui/app/mod.rs:1610-1650` 以及 `tui/model_wizard.rs` 中的错误状态字段/方法（确认是否有 `set_error` 或 `probe_error` 可复用）。

- [ ] **Step 2: Write failing test for save failure keeping wizard open**

在 `tui/app/popups.rs` 或 `tui/app/tests.rs` 编写测试：
- 指定一个不可写的 `models_path`（如指向已存在目录的路径，确保 `append_model_with_outcome` 返回 `Err`）；
- 验证 `handle_wizard_action`（或返回结构体）明确标记 `saved == false` 并记录错误，且主循环（或封装函数）在写盘失败时不清空 `popups.model_wizard`；
- 再测写盘成功且非首次默认时 `saved == true`、`command == None`，向导正常关闭并重载 `models`。

- [ ] **Step 3: Run test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(wizard)'
```
Expected: 新增的保存失败测试 FAIL。

- [ ] **Step 4: Return explicit save outcome and gate wizard close on `saved`**

1. 定义：
   ```rust
   pub(crate) struct WizardActionOutcome {
       pub(crate) saved: bool,
       pub(crate) command: Option<crate::DriverControl>,
       pub(crate) save_error: Option<String>,
   }
   ```
   更新 `handle_wizard_action` 返回 `WizardActionOutcome`：
   - `WizardAction::Save` 成功：`saved: true, command, save_error: None`；
   - `WizardAction::Save` 失败：写入历史报错分隔线，返回 `saved: false, command: None, save_error: Some(error.to_string())`；
   - 其他分支：`saved: false, command: None, save_error: None`。
2. 在 `tui/app/mod.rs` 的 `model_probe` 分支（约 L1620-1650）：
   - 用 `let result = handle_wizard_action(...);`
   - 若 `result.saved` 为真，下发 `result.command`、重载 `self.models.reload()`、关闭 `self.popups.model_wizard = None`；
   - 若 `result.save_error` 为 `Some(err)`，保持 `self.popups.model_wizard` 打开，并将错误展示到向导状态中（以便用户在不关闭向导的情况下看到原因并重试）。

- [ ] **Step 5: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(wizard)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "fix(tui): keep model wizard open when saving models.toml fails"
```

---

### Task 6: 旁问（Side View）4 处边界修复

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/side_flow.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`

- [ ] **Step 1: Write failing tests covering all 4 side-view edge cases**

在 `tui/app/tests.rs`（或 `side_flow.rs` 的 `#[cfg(test)]`）添加 4 个测试：
1. 父审批命令模式下输入非白名单命令（如 `/clear`）并回车：验证历史中有拒绝提示、模式仍停留在 `ApprovalInputMode::Command`、且 `input.buffer` 仍保留 `"/clear"`（未被 `saved_draft` 覆盖清空）。
2. 主视图 `/side hello` 在 `SideDriverCommand` channel 已关闭或满时：验证主历史中写入明确的失败提示分隔线，而不是静默无输出。
3. 旁问视图中打开 `Ctrl+P` runtime popup（`runtime_popup.blocks_text_input() == true`）后发送 `Event::Paste("leaked".into())`：验证 `"leaked"` 未写入 `side.input.buffer`。
4. 旁问视图中在宽/矮终端（如 `120×10`）下按 `Ctrl+U`：验证 `side.history` 的最大滚动边界按当前帧真实尺寸计算，而非写死的 `80×24`。

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(side)'
```
Expected: 新增的 4 个测试 FAIL。

- [ ] **Step 3: Implement the 4 side-view fixes**

1. `tui/app/side_flow.rs`：
   - 定义 `enum ApprovalCommandOutcome { Executed(KeyOutcome), Rejected }`，让 `exec_approval_command` 在白名单外命令路径返回 `ApprovalCommandOutcome::Rejected`（保留 `input.insert_str(&text)`），合法命令路径返回 `ApprovalCommandOutcome::Executed(outcome)`。
   - 在 `route_parent_approval_key` 中，仅在 `Executed` 时切回 `Decision`、`input.clear()` 并恢复 `saved_draft`；`Rejected` 时直接返回 `ApprovalRoute::Handled(KeyOutcome::None)`。
2. `tui/app/side_flow.rs` 主视图 `SideInput::Open`：
   - 处理 `commands.try_send(...)` 的 `Err(TrySendError::Full(_))` 与 `Err(TrySendError::Closed(_))`，调用 `notice(history, ...)` 给出明确提示；若本次是首次创建 `entry_id` 且发送失败，回滚 `side.entry_id = None`。
3. `tui/app/mod.rs` `Event::Paste(text)`：
   - 在 `if self.side.in_side()` 分支中，先检查 `if self.popups.runtime_popup.blocks_text_input() { continue; }`，再调用 `handle_side_paste`。
4. `tui/app/side_flow.rs` 与调用方（`tui/app/mod.rs`）：
   - 给 `handle_side_key` 传入当前帧的历史区真实宽高（`history_width: u16, history_height: u16`），在 `Ctrl+U` 分支用 `let text_width = side.history.text_width(history_width, history_height); let max = side.history.max_scroll_offset(text_width, history_height);` 替换硬编码 `(80, 24)`。

- [ ] **Step 4: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(side)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/side_flow.rs yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "fix(tui): fix side-view approval draft, open error, paste leak, and scroll size"
```

---

### Task 7: 实时历史、回放一致性与 `PersistentBadge::Sleeping` 展示

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/history.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/replay.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs`

- [ ] **Step 1: Write failing unit tests for all 4 items**

1. `tui/history.rs`：`push_event(ToolCall { id: "c1", ... })` 后直接 `push_event(AgentEvent::Cancelled)`，断言产生一条对应 `id: "c1"` 的 `HistoryCell::ToolResult { result_text: "中断", is_error: false, .. }` 且紧随 `Separator("Interrupted")`；已完成（已有 `ToolResult`）的旧工具卡不会被重复补结果。
2. `tui/history.rs` 与 `tui/replay.rs`：
   - 实时 `push_event(AgentEvent::ThinkingBlock { text: "".into(), token: ThinkingToken::Redacted("enc".into()) })` 后，历史中存在一条折叠态 `HistoryCell::Reasoning` 占位块（含 `"（思考内容已加密或省略）"`）；
   - 回放 `items_to_cells(&[Item::Thinking { id: "t1".into(), text: "".into(), redacted: true }])` 产生逐字相同的折叠态 `HistoryCell::Reasoning` 占位块；
   - 若此前已有 `ReasoningDelta` 写入明文推理，再收到对应 `ThinkingBlock` 不会重复压第二条 `Reasoning`。
3. `tui/history.rs`：在没有 `"正在压缩对话..."` 分隔线时调用 `replace_pending_compaction("压缩完成".into())`，断言末尾新增一条 `Separator { label: Some("压缩完成") }` 而非静默丢弃。
4. `tui/statusbar.rs`：`PersistentBadge::Sleeping { seconds: 30, reason: None }.label()` 包含 `"30s"`；`PersistentBadge::Sleeping { seconds: 30, reason: Some("等待 CI 完成".into()) }.label()` 包含 `"30s"` 与 `"等待 CI 完成"`；超长 reason 会被截断带 `…`。

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(history) | test(replay) | test(statusbar)'
```
Expected: 新增测试 FAIL（注意检查 `tui/replay.rs` 原有测试中是否有专门断言 `redacted: true` 被跳过的旧用例，若有则同步按新 spec 更新该用例）。

- [ ] **Step 3: Implement history, replay, and statusbar fixes**

1. 定义共享常量（可在 `tui/cell.rs` 或 `tui/history.rs` `pub(crate) const REDACTED_THINKING_PLACEHOLDER: &str = "（思考内容已加密或省略）";`）。
2. `tui/history.rs`：
   - `AgentEvent::Cancelled`：收集所有 `HistoryCell::ToolCall { id, state: CallState::Running, .. }` 中尚无匹配 `HistoryCell::ToolResult` 的 `id`，依次追加 `HistoryCell::ToolResult { id, result_text: "中断".to_string(), is_error: false, expanded: false }`，再追加 `HistoryCell::Separator { label: Some("Interrupted".into()) }`。
   - `AgentEvent::ThinkingBlock { text, .. }`：若 `text.is_empty()`，当尾部不是已有内容的 `HistoryCell::Reasoning` 时压入折叠态 `HistoryCell::Reasoning { text: REDACTED_THINKING_PLACEHOLDER.to_string(), expanded: false }`；若 `text` 非空且尾部不是 `HistoryCell::Reasoning`，压入折叠态 `HistoryCell::Reasoning { text, expanded: false }`。
   - `replace_pending_compaction`：找不到 `"正在压缩对话..."` 时改为 `self.cells.push(HistoryCell::Separator { label: Some(label) });`。
3. `tui/replay.rs`：
   - `Item::Thinking { text, redacted, .. }`：当 `*redacted || text.is_empty()` 时，推入 `HistoryCell::Reasoning { text: REDACTED_THINKING_PLACEHOLDER.to_string(), expanded: false }`。
4. `tui/statusbar.rs`：
   - 更新 `PersistentBadge::label(&self) -> std::borrow::Cow<'static, str>`：
     - `Self::Persistent => Cow::Borrowed("∞ Persistent")`
     - `Self::Sleeping { seconds, reason }`: 若 `reason` 去空白后非空，截断至 24 显示宽度并拼为 `format!("∞ Sleeping {seconds}s · {short}")`，否则 `format!("∞ Sleeping {seconds}s")`。

- [ ] **Step 4: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(history) | test(replay) | test(statusbar)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/history.rs yi-agent-rs/crates/yi-agent/src/tui/replay.rs yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs yi-agent-rs/crates/yi-agent/src/tui/cell.rs
git commit -m "fix(tui): align live/replay cancelled tools and thinking blocks, show sleep details"
```

---

### Task 8: 帮助文档、命令用法与弹窗底栏提示对齐

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/control_commands.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/trace.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs`

- [ ] **Step 1: Verify exact implemented keybindings in `popups.rs` and `kanban_popup.rs`**

快速读取确认：
- `tui/app/popups.rs:1120-1180`（Agents 详情的 `Enter` 与 `c` 键实际行为）
- `tui/kanban_popup.rs:300-355`（Board 的 `R`/`a` 键与详情 `PageUp`/`PageDown` 实际行为）

- [ ] **Step 2: Write failing tests for `/help`, `/cancel`, `/effort`, and popup footers**

1. `tui/slash.rs`：
   - `help_text_with_flag(Some("approve"), true)` 返回包含不可用提示与 `unavailable_reason()` 文案，而不是伪装成可用命令。
   - `SlashCommand::Effort.argument_usage()` 和 `parse_effort_args("bad")` 错误消息包含 `status`。
2. `control_commands.rs`：`ControlCommand::Cancel.spec().usage` 包含 `--confirm <token>`。
3. `tui/trace.rs`：Agents 列表 footer 包含 `↑/↓`（或 `j/k`），详情 footer 包含 `Enter` 与 `c` 对应提示。
4. `tui/kanban_popup.rs`：详情 footer 包含 `PgUp/PgDn`，Board 在线 footer 包含 `R` / `a` 对应提示，loading 状态（`snapshot == None`）不包含 `m 合并` 和 `t 开关`。

- [ ] **Step 3: Run tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(slash) | test(control_commands) | test(trace) | test(kanban_popup)'
```
Expected: 新增测试 FAIL。

- [ ] **Step 4: Apply copy & footer alignments**

1. `tui/slash.rs::help_text_with_flag`：
   ```rust
   Some(command) => {
       if let Some(reason) = command.unavailable_reason() {
           format!("/{} 当前不可用：{reason}", command.name())
       } else {
           format!(
               "/{}{}\n{}",
               command.name(),
               command
                   .argument_usage()
                   .map(|usage| format!(" {usage}"))
                   .unwrap_or_default(),
               command.description()
           )
       }
   }
   ```
2. `tui/slash.rs`：更新 `SlashCommand::Effort` 的 `argument_usage()` 和 `parse_effort_args` 错误提示补齐 `status`。
3. `control_commands.rs`：`Self::Cancel` 的 usage 更新为 `"<task-id> [--recursive] [--confirm <token>]"`。
4. `tui/trace.rs` 与 `tui/kanban_popup.rs`：按 Step 1 核实后的真实按键行为更新 footer 文本，并确保 loading 态移除不可用操作。

- [ ] **Step 5: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(slash) | test(control_commands) | test(trace) | test(kanban_popup)'
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/slash.rs yi-agent-rs/crates/yi-agent/src/control_commands.rs yi-agent-rs/crates/yi-agent/src/tui/trace.rs yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs
git commit -m "fix(tui): align /help unavailable commands, usage strings, and popup footers"
```

---

### Task 9: 最终回归验证

- [ ] **Step 1: Format and run `just ci-fast`**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: 全绿，无未格式化 diff、无新增 clippy warning。

- [ ] **Step 2: Run full `just ci`**

Run (in `yi-agent-rs/`):
```bash
just ci
```
Expected: 全绿，所有门禁通过。
