# TUI `/model` 方向键交互选择器 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 TUI 中裸敲 `/model` 直接打开方向键交互选择器作为统一入口面板（支持切换本会话模型、跟随全局默认、新增模型、设置默认模型、设置子 agent 模型），同时完整保留所有命令行带参用法。

**Architecture:** 扩展 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 中已有的 `ModelPicker` 模态弹窗：给 `ModelPickerKind` 新增 `Session` 变体，用强类型 `PickerItem` 枚举替代 `entries: Vec<String>` + 哨兵字符串；通过 `InterceptContext` 注入 `session_ui` 处理会话切换与子选择器 `Esc` 返回；在 `render_model_picker` 中支持模型详情与正交标记渲染、不可选 `── 操作 ──` 分隔行及基于显示行的滚动窗口。

**Tech Stack:** Rust (`yi-agent` crate), `ratatui`, `crossterm`, `tokio::sync::mpsc`, `yi_agent_runtime::models`.

## Global Constraints

- 交互全程仅依赖上下方向键（兼容 `j`/`k`）+ `Enter` 确认 + `Esc` 取消，不增加额外动作快捷键。
- 完整保留既有命令行带参用法：`/model <name>`、`/model default`、`/model add`、`/model set-default`、`/model set-subagent`。
- 旁支会话（`side_session`）继续拒绝 `/model`。
- 选择器打开期间继续吞掉所有按键与 `Event::Paste`，不泄漏到输入框。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just test-crate yi-agent`（收尾跑 `just ci`）。
- Commit message 不写 `Co-Authored-By` 行，使用 conventional commits 风格。

---

## File Structure

- Modify `yi-agent-rs/crates/yi-agent/src/tui/app.rs`
  - `ModelPickerKind` / `ModelPickerAction` / `PickerItem` / `ModelPicker`（核心数据模型与构造方法）
  - `execute_slash_command` 与 `run_loop` 的 `KeyOutcome::OpenModelPicker` 分支（裸 `/model` 入口）
  - `InterceptContext` 与 `handle_key_intercepts` 的 `popup_stack.model_picker` 分支（切换模型 / 跟随默认 / 打开向导 / 切入子选择器与 `Esc` 返回）
  - `render_model_picker`（渲染条目、正交标记、分隔行与可视区滚动）
  - 单元测试（`#[cfg(test)] mod tests`）
- Modify `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
  - 更新 `SlashCommand::Model.description()` 文案为 `"选择或管理模型"`

---

### Task 1: 升级 `ModelPicker` 数据模型以支持 `Session` 统一面板

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs:1068-1130`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/app.rs` (`#[cfg(test)] mod tests` 末尾 `ModelPicker` 测试区，约 16180 行)

**Interfaces:**
- Consumes: `yi_agent_runtime::models::ModelCatalog`
- Produces:
  - `enum ModelPickerKind { Session, Default, Subagent }`
  - `enum ModelPickerAction { AddModel, OpenSetDefault, OpenSetSubagent }`
  - `enum PickerItem { Model { name: String, provider: String, model: String, is_default: bool, is_subagent: bool, is_current: bool }, FollowGlobal, Action(ModelPickerAction) }`
  - `struct ModelPicker { kind: ModelPickerKind, items: Vec<PickerItem>, selected: usize, return_to_session: bool }`
  - `ModelPicker::new(kind: ModelPickerKind, catalog: &ModelCatalog) -> Self`（用于 `Default`/`Subagent`，`return_to_session = false`）
  - `ModelPicker::new_subpicker(kind: ModelPickerKind, catalog: &ModelCatalog, return_to_session: bool) -> Self`
  - `ModelPicker::new_session(catalog: &ModelCatalog, current_model_ref: Option<&str>) -> Self`
  - `ModelPicker::selected_item(&self) -> Option<&PickerItem>`
  - `ModelPicker::selected_name(&self) -> Option<Option<String>>`（兼容既有测试与 `Default`/`Subagent` 写盘路径）
  - `ModelPicker::move_up(&mut self)` / `ModelPicker::move_down(&mut self)`

- [ ] **Step 1: Write the failing unit tests for `ModelPicker::new_session` and `PickerItem`**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 的 `picker_movement_clamps_at_both_ends` 测试后面添加测试：

```rust
    /// `Session` 面板列出所有模型 + 跟随全局默认 + 三个动作项，
    /// 并预选当前生效模型（覆盖优先于全局默认）。
    #[test]
    fn session_picker_preselects_current_override_or_default() {
        let mut catalog = model_catalog_for_tests();
        catalog.subagent_model = Some("C".into());

        // 有会话覆盖 B：预选 B，且 B 标 is_current，A 标 is_default，C 标 is_subagent。
        let picker = ModelPicker::new_session(&catalog, Some("B"));
        assert_eq!(picker.kind, ModelPickerKind::Session);
        assert_eq!(picker.selected, 1);
        assert!(matches!(
            picker.selected_item(),
            Some(PickerItem::Model {
                name,
                is_current: true,
                is_default: false,
                is_subagent: false,
                ..
            }) if name == "B"
        ));
        // 条目顺序：A, B, C, FollowGlobal, AddModel, OpenSetDefault, OpenSetSubagent
        assert_eq!(picker.items.len(), 7);
        assert!(matches!(picker.items[3], PickerItem::FollowGlobal));
        assert!(matches!(
            picker.items[4],
            PickerItem::Action(ModelPickerAction::AddModel)
        ));
        assert!(matches!(
            picker.items[5],
            PickerItem::Action(ModelPickerAction::OpenSetDefault)
        ));
        assert!(matches!(
            picker.items[6],
            PickerItem::Action(ModelPickerAction::OpenSetSubagent)
        ));

        // 无会话覆盖：回落预选 default_model（A）。
        let picker_default = ModelPicker::new_session(&catalog, None);
        assert_eq!(picker_default.selected, 0);
        assert!(matches!(
            picker_default.selected_item(),
            Some(PickerItem::Model {
                name,
                is_current: true,
                is_default: true,
                ..
            }) if name == "A"
        ));
    }

    /// 清单为空时，`Session` 面板仅提供「+ 新增模型」，避免无意义的空操作项。
    #[test]
    fn session_picker_with_empty_catalog_only_offers_add_model() {
        let empty = yi_agent_runtime::models::ModelCatalog::default();
        let picker = ModelPicker::new_session(&empty, None);
        assert_eq!(picker.items.len(), 1);
        assert_eq!(picker.selected, 0);
        assert!(matches!(
            picker.selected_item(),
            Some(PickerItem::Action(ModelPickerAction::AddModel))
        ));
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib session_picker_`
Expected: FAIL to compile (`ModelPickerKind::Session`, `ModelPicker::new_session`, `PickerItem`, `ModelPickerAction` not found).

- [ ] **Step 3: Implement `ModelPickerKind::Session`, `ModelPickerAction`, `PickerItem`, and updated `ModelPicker`**

替换 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 中 `ModelPickerKind` 到 `impl ModelPicker` 的定义（约 1068-1129 行）：

```rust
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
}

/// `Session` 面板末尾的管理动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelPickerAction {
    AddModel,
    OpenSetDefault,
    OpenSetSubagent,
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
}

/// subagent / session 选择器中「跟随全局默认」项的展示文案。
const FOLLOW_GLOBAL_LABEL: &str = "（跟随全局默认）";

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
        debug_assert!(kind != ModelPickerKind::Session);
        let mut items: Vec<PickerItem> = Vec::new();
        if kind == ModelPickerKind::Subagent {
            items.push(PickerItem::FollowGlobal);
        }
        for entry in &catalog.models {
            let is_default = catalog.default_model.as_deref() == Some(entry.name.as_str());
            let is_subagent = catalog.subagent_model.as_deref() == Some(entry.name.as_str());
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
            ModelPickerKind::Session => None,
        };
        let selected = current
            .and_then(|name| {
                items.iter().position(|item| {
                    matches!(item, PickerItem::Model { name: n, .. } if n == &name)
                })
            })
            .unwrap_or(0);
        Self {
            kind,
            items,
            selected,
            return_to_session,
        }
    }

    fn new_session(
        catalog: &yi_agent_runtime::models::ModelCatalog,
        current_model_ref: Option<&str>,
    ) -> Self {
        if catalog.models.is_empty() {
            return Self {
                kind: ModelPickerKind::Session,
                items: vec![PickerItem::Action(ModelPickerAction::AddModel)],
                selected: 0,
                return_to_session: false,
            };
        }
        let mut items: Vec<PickerItem> = Vec::with_capacity(catalog.models.len() + 4);
        for entry in &catalog.models {
            let is_default = catalog.default_model.as_deref() == Some(entry.name.as_str());
            let is_subagent = catalog.subagent_model.as_deref() == Some(entry.name.as_str());
            let is_current = match current_model_ref {
                Some(name) => entry.name == name,
                None => is_default,
            };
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

        let selected = items
            .iter()
            .position(|item| matches!(item, PickerItem::Model { is_current: true, .. }))
            .unwrap_or(0);
        Self {
            kind: ModelPickerKind::Session,
            items,
            selected,
            return_to_session: false,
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
            PickerItem::Action(_) => None,
        }
    }
}
```

同时更新所有直接引用 `picker.entries` 或穷举 `ModelPickerKind` 的现有位置（在 Task 2/3 细化前先保证编译通过）：
- `render_model_picker` 中临时补齐 `ModelPickerKind::Session => "选择模型"` 并改用 `picker.items`（Task 3 会完整改造渲染）。
- `handle_key_intercepts` 中对 `ModelPickerKind::Session` 先留一个 `unreachable!()` 或空分支占位（Task 2 立即替换），以及 `set_subagent_picker_first_row_writes_none` / `set_default_picker_has_no_clear_row` / `picker_movement_clamps_at_both_ends` 中把 `picker.entries` 改为 `picker.items`（`set_subagent_picker_first_row_writes_none` 断言 `matches!(picker.items.first(), Some(PickerItem::FollowGlobal))`）。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib "session_picker_|set_subagent_picker|set_default_picker|picker_movement"`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): upgrade ModelPicker with PickerItem and Session kind"
```

---

### Task 2: 接线裸 `/model` 入口与 `Session` 面板模态按键流转

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`
  - `InterceptContext`（约 3178 行）及调用点（约 1888 行与测试约 15620 行）
  - `execute_slash_command` 的 `SlashCommand::Model` 分支（约 5275-5306 行）
  - `run_loop` 的 `KeyOutcome::OpenModelPicker` 分支（约 2042 行）
  - `handle_key_intercepts` 的 `popup_stack.model_picker` 分支（约 3330-3408 行）
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs:110`

**Interfaces:**
- Consumes: Task 1 的 `ModelPickerKind::Session`, `ModelPickerAction`, `PickerItem`, `ModelPicker::new_session`, `ModelPicker::new_subpicker`, `ModelPicker::selected_item`
- Produces:
  - 裸 `/model` → `KeyOutcome::OpenModelPicker(ModelPickerKind::Session)`
  - `dispatch_session_model_switch(selection: Option<String>, channel: &mpsc::Sender<DriverControl>, session_ui: &mut SessionUi, history: &mut HistoryState, width: u16)`
  - 完整的 `Session` / `Default` / `Subagent` 模态按键处理（含 `Esc` 从子选择器返回 `Session`）

- [ ] **Step 1: Write failing tests for bare `/model` entry and modal key transitions**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 测试模块中添加以下测试：

```rust
    /// 裸敲 `/model` 打开 `Session` 统一选择器，不再向历史区倾倒纯文本清单。
    #[test]
    fn bare_model_command_opens_session_picker() {
        let catalog = model_catalog_for_tests();
        let mut history = HistoryState::new();
        let cost = CostTracker::new();
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel(1);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel(1);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel(1);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel(4);
        let mut queued = crate::tui::queued::DeliveredInterjections::default();
        let mcp = std::sync::Arc::new(yi_agent_mcp::McpManager::empty());
        let config = snapshot_for_tests();

        let outcome = execute_slash_command(
            SlashCommand::Model,
            None,
            &mut history,
            80,
            &cost,
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            std::path::Path::new("."),
            &mut queued,
            &mcp,
            &config,
            "model-a",
            None,
            &catalog,
            None,
            EffortSource::Unset,
            None,
        );
        assert!(matches!(
            outcome,
            KeyOutcome::OpenModelPicker(ModelPickerKind::Session)
        ));
        assert!(history.is_empty(), "裸 /model 不再往历史区写纯文本清单");
    }

    /// 在 `Session` 面板选模型或「跟随全局默认」按 Enter：下发 SetModel、更新 current_model_ref 并关闭弹窗。
    #[test]
    fn session_picker_enter_dispatches_model_switch_and_follow_global() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let mut state = ModelState::new(model_catalog_for_tests(), path);
        let mut stack = PopupStack::new();
        let mut session_ui = SessionUi::new("model-a".to_string());
        let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
        let notifier = crate::tui::notify::Notifier::new(
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            &crate::tui::notify::TerminalEnv::from_process(),
        );
        let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
        let mut history = HistoryState::new();
        let (input, _input_rx) = tokio::sync::mpsc::channel(1);
        let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
        let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
        let (control, mut control_rx) = tokio::sync::mpsc::channel(4);
        let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
        let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
        let layout = LayoutInfo {
            chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
        };

        // 打开面板（预选 A），下移一次选 B，按 Enter。
        stack.model_picker = Some(ModelPicker::new_session(state.catalog(), None));
        let mut send_key = |code: KeyCode| {
            handle_key_intercepts(
                KeyEvent::new(code, KeyModifiers::NONE),
                &mut InterceptContext {
                    popup_stack: &mut stack,
                    loop_bk: &mut bookkeeping,
                    history: &mut history,
                    workdir: dir.path(),
                    process_manager: &manager,
                    channels: &channels,
                    layout: &layout,
                    model_state: &mut state,
                    session_ui: &mut session_ui,
                },
            )
        };
        assert!(send_key(KeyCode::Down));
        assert!(send_key(KeyCode::Enter));
        assert!(stack.model_picker.is_none());
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(crate::DriverControl::SetModel(Some("B".into())))
        );
        assert_eq!(session_ui.current_model_ref.as_deref(), Some("B"));

        // 再次打开（预选 B，索引 1），下移两次到 FollowGlobal（索引 3），按 Enter。
        stack.model_picker = Some(ModelPicker::new_session(
            state.catalog(),
            session_ui.current_model_ref.as_deref(),
        ));
        assert!(send_key(KeyCode::Down));
        assert!(send_key(KeyCode::Down));
        assert!(send_key(KeyCode::Enter));
        assert!(stack.model_picker.is_none());
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(crate::DriverControl::SetModel(None))
        );
        assert_eq!(session_ui.current_model_ref, None);
    }

    /// control 通道已关闭时，选择模型失败不应更新 `current_model_ref`，并在历史区写提示。
    #[test]
    fn session_picker_switch_failure_preserves_ref_and_reports_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let mut state = ModelState::new(model_catalog_for_tests(), path);
        let mut stack = PopupStack::new();
        let mut session_ui = SessionUi::new("model-a".to_string());
        session_ui.current_model_ref = Some("A".into());
        let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
        let notifier = crate::tui::notify::Notifier::new(
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            &crate::tui::notify::TerminalEnv::from_process(),
        );
        let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
        let mut history = HistoryState::new();
        let (input, _input_rx) = tokio::sync::mpsc::channel(1);
        let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
        let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
        let (control, control_rx) = tokio::sync::mpsc::channel(1);
        drop(control_rx); // 通道已关闭
        let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
        let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
        let layout = LayoutInfo {
            chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
        };

        stack.model_picker = Some(ModelPicker::new_session(state.catalog(), Some("A")));
        handle_key_intercepts(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut InterceptContext {
                popup_stack: &mut stack,
                loop_bk: &mut bookkeeping,
                history: &mut history,
                workdir: dir.path(),
                process_manager: &manager,
                channels: &channels,
                layout: &layout,
                model_state: &mut state,
                session_ui: &mut session_ui,
            },
        );
        handle_key_intercepts(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut InterceptContext {
                popup_stack: &mut stack,
                loop_bk: &mut bookkeeping,
                history: &mut history,
                workdir: dir.path(),
                process_manager: &manager,
                channels: &channels,
                layout: &layout,
                model_state: &mut state,
                session_ui: &mut session_ui,
            },
        );
        assert!(stack.model_picker.is_none());
        assert_eq!(session_ui.current_model_ref.as_deref(), Some("A"));
        assert!(
            separator_labels(&history)
                .iter()
                .any(|s| s.contains("模型切换未下发"))
        );
    }

    /// 动作流转：`+ 新增模型` 打开向导；`设置默认模型...` 进入子选择器，按 Esc 返回 Session 面板；
    /// 直接 `/model set-default` 打开的子选择器按 Esc 直接关闭。
    #[test]
    fn session_picker_actions_and_subpicker_esc_navigation() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let mut state = ModelState::new(model_catalog_for_tests(), path);
        let mut stack = PopupStack::new();
        let mut session_ui = SessionUi::new("model-a".to_string());
        let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
        let notifier = crate::tui::notify::Notifier::new(
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            &crate::tui::notify::TerminalEnv::from_process(),
        );
        let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
        let mut history = HistoryState::new();
        let (input, _input_rx) = tokio::sync::mpsc::channel(1);
        let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
        let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
        let (control, _control_rx) = tokio::sync::mpsc::channel(4);
        let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
        let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
        let layout = LayoutInfo {
            chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
        };

        // 1) 从 Session 选 OpenSetDefault（索引 5）→ 进入 Default 子选择器，Esc 返回 Session。
        let mut picker = ModelPicker::new_session(state.catalog(), None);
        picker.selected = 5;
        stack.model_picker = Some(picker);
        handle_key_intercepts(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut InterceptContext {
                popup_stack: &mut stack,
                loop_bk: &mut bookkeeping,
                history: &mut history,
                workdir: dir.path(),
                process_manager: &manager,
                channels: &channels,
                layout: &layout,
                model_state: &mut state,
                session_ui: &mut session_ui,
            },
        );
        assert_eq!(
            stack.model_picker.as_ref().map(|p| (p.kind, p.return_to_session)),
            Some((ModelPickerKind::Default, true))
        );
        handle_key_intercepts(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut InterceptContext {
                popup_stack: &mut stack,
                loop_bk: &mut bookkeeping,
                history: &mut history,
                workdir: dir.path(),
                process_manager: &manager,
                channels: &channels,
                layout: &layout,
                model_state: &mut state,
                session_ui: &mut session_ui,
            },
        );
        assert_eq!(
            stack.model_picker.as_ref().map(|p| p.kind),
            Some(ModelPickerKind::Session)
        );

        // 2) 从 Session 选 AddModel（索引 4）→ 关闭 picker，打开 model_wizard。
        stack.model_picker.as_mut().unwrap().selected = 4;
        handle_key_intercepts(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut InterceptContext {
                popup_stack: &mut stack,
                loop_bk: &mut bookkeeping,
                history: &mut history,
                workdir: dir.path(),
                process_manager: &manager,
                channels: &channels,
                layout: &layout,
                model_state: &mut state,
                session_ui: &mut session_ui,
            },
        );
        assert!(stack.model_picker.is_none());
        assert!(stack.model_wizard.is_some());
        stack.model_wizard = None;

        // 3) 直接打开 Default 子选择器（return_to_session = false），Esc 直接关闭。
        stack.model_picker = Some(ModelPicker::new(ModelPickerKind::Default, state.catalog()));
        handle_key_intercepts(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut InterceptContext {
                popup_stack: &mut stack,
                loop_bk: &mut bookkeeping,
                history: &mut history,
                workdir: dir.path(),
                process_manager: &manager,
                channels: &channels,
                layout: &layout,
                model_state: &mut state,
                session_ui: &mut session_ui,
            },
        );
        assert!(stack.model_picker.is_none());
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib "bare_model_command_|session_picker_enter_|session_picker_switch_|session_picker_actions_"`
Expected: FAIL (`InterceptContext` has no field `session_ui`, `bare_model_command_opens_session_picker` fails assertion).

- [ ] **Step 3: Wire up `InterceptContext`, `execute_slash_command`, `run_loop`, `handle_key_intercepts`, and `slash.rs`**

1. `InterceptContext` 增加 `session_ui: &'a mut SessionUi` 字段，并在 `run_loop`（约 1888 行）与已有测试 `review_empty_default_picker_does_not_write`（约 15620 行）补上 `session_ui: &mut session_ui`。
2. 在 `app.rs` 中新增辅助函数：

```rust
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
```

3. `execute_slash_command` 的 `SlashCommand::Model` 分支改为：

```rust
        SlashCommand::Model => {
            match args.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
                None => return KeyOutcome::OpenModelPicker(ModelPickerKind::Session),
                Some("add") => return KeyOutcome::OpenModelWizard,
                Some("set-default") => {
                    return KeyOutcome::OpenModelPicker(ModelPickerKind::Default);
                }
                Some("set-subagent") => {
                    return KeyOutcome::OpenModelPicker(ModelPickerKind::Subagent);
                }
                _ => {}
            }
            if let Some(command) =
                handle_model_command(args.as_deref(), catalog, current_model_ref, history, width)
            {
                let selection = match &command {
                    crate::DriverControl::SetModel(selection) => selection.clone(),
                    _ => None,
                };
                if control_tx.blocking_send(command).is_ok() {
                    return KeyOutcome::ModelSelected(selection);
                }
            }
            KeyOutcome::None
        }
```

4. `run_loop` 的 `KeyOutcome::OpenModelPicker(kind)` 分支改为：

```rust
                    KeyOutcome::OpenModelPicker(kind) => {
                        popup_stack.model_picker = Some(match kind {
                            ModelPickerKind::Session => ModelPicker::new_session(
                                model_state.catalog(),
                                session_ui.current_model_ref.as_deref(),
                            ),
                            ModelPickerKind::Default | ModelPickerKind::Subagent => {
                                ModelPicker::new(kind, model_state.catalog())
                            }
                        });
                    }
```

5. `handle_key_intercepts` 中的 `popup_stack.model_picker` 分支改为：

```rust
    if popup_stack.model_picker.is_some() {
        enum PickerTransition {
            Keep,
            Close,
            ReturnToSession,
            OpenWizard,
            OpenSubpicker(ModelPickerKind),
        }

        let mut transition = PickerTransition::Keep;
        let mut wrote = false;
        {
            let picker = popup_stack
                .model_picker
                .as_mut()
                .expect("just checked is_some");
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => picker.move_up(),
                KeyCode::Down | KeyCode::Char('j') => picker.move_down(),
                KeyCode::Esc => {
                    transition = if picker.return_to_session {
                        PickerTransition::ReturnToSession
                    } else {
                        PickerTransition::Close
                    };
                }
                KeyCode::Enter => match picker.kind {
                    ModelPickerKind::Session => {
                        match picker.selected_item().cloned() {
                            Some(PickerItem::Model { name, .. }) => {
                                dispatch_session_model_switch(
                                    Some(name),
                                    &channels.control,
                                    session_ui,
                                    history,
                                    layout.chunks[0].width,
                                );
                                transition = PickerTransition::Close;
                            }
                            Some(PickerItem::FollowGlobal) => {
                                dispatch_session_model_switch(
                                    None,
                                    &channels.control,
                                    session_ui,
                                    history,
                                    layout.chunks[0].width,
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
                            None => transition = PickerTransition::Close,
                        }
                    }
                    kind @ (ModelPickerKind::Default | ModelPickerKind::Subagent) => {
                        let Some(selected) = picker.selected_name() else {
                            history.push(
                                HistoryCell::Separator {
                                    label: Some(
                                        "没有可选模型，请先用 /model add 新增模型".into(),
                                    ),
                                },
                                layout.chunks[0].width,
                            );
                            popup_stack.model_picker = None;
                            return true;
                        };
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
                            ModelPickerKind::Session => unreachable!(),
                        };
                        match result {
                            Ok(()) => {
                                wrote = true;
                                let what = match kind {
                                    ModelPickerKind::Default => "默认模型",
                                    ModelPickerKind::Subagent => "子 agent 模型",
                                    ModelPickerKind::Session => unreachable!(),
                                };
                                let value = selected
                                    .clone()
                                    .unwrap_or_else(|| "跟随全局默认".to_string());
                                history.push(
                                    HistoryCell::Separator {
                                        label: Some(format!(
                                            "{what}: {value}。本会话不受影响；要切过去用 /model <name>"
                                        )),
                                    },
                                    layout.chunks[0].width,
                                );
                            }
                            Err(error) => {
                                wrote = false;
                                history.push(
                                    HistoryCell::Separator {
                                        label: Some(format!("设置失败: {error}")),
                                    },
                                    layout.chunks[0].width,
                                );
                            }
                        }
                        transition = PickerTransition::Close;
                    }
                },
                _ => {}
            }
        }
        if wrote {
            model_state.reload();
        }
        match transition {
            PickerTransition::Keep => {}
            PickerTransition::Close => {
                popup_stack.model_picker = None;
            }
            PickerTransition::ReturnToSession => {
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
```

6. `yi-agent-rs/crates/yi-agent/src/tui/slash.rs:110` 更新为：

```rust
            SlashCommand::Model => "选择或管理模型",
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib "bare_model_command_|session_picker_|review_empty_default_picker|review_picker_paste"`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs yi-agent-rs/crates/yi-agent/src/tui/slash.rs
git commit -m "feat(tui): open interactive model picker on bare /model"
```

---

### Task 3: 完善 `render_model_picker` 渲染（详情、正交标记、分隔行与可视区滚动）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs:4834-4888`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes: Task 1 的 `ModelPicker`, `ModelPickerKind`, `PickerItem`, `ModelPickerAction`, `FOLLOW_GLOBAL_LABEL`
- Produces:
  - `format_picker_item(kind: ModelPickerKind, item: &PickerItem) -> String`（纯函数，便于单测和渲染共用）
  - 更新后的 `render_model_picker(frame, picker, area, theme)`：
    - 标题：`Session` → `选择模型`、`Default` → `选择默认模型`、`Subagent` → `选择子 agent 模型`
    - 宽度：`area.width.saturating_sub(4).clamp(44, 76).min(area.width)`（`Session`）或沿用通用宽度 `clamp(44, 76)`
    - 模型区与动作区之间插入不可选分隔行 `  ── 操作 ──`
    - 滚动基于渲染行下标（含分隔行），确保超长列表移动到末尾动作项时选中行仍在可视区内
    - 底部提示行：`↑↓ 选择 · Enter 确认 · Esc 取消`

- [ ] **Step 1: Write failing tests for rendering marks, separator, and scrolling**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 测试模块中添加：

```rust
    /// `Session` 面板渲染：正交标记、分隔行、提示栏均出现。
    #[test]
    fn session_picker_renders_marks_separator_and_hint() {
        let mut catalog = model_catalog_for_tests();
        catalog.subagent_model = Some("C".into());
        let picker = ModelPicker::new_session(&catalog, Some("B"));

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let theme = TuiTheme::dark();
        terminal
            .draw(|f| {
                render_model_picker(f, &picker, f.area(), theme);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..24 {
            for x in 0..80 {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(rendered.contains("选择模型"), "{rendered}");
        assert!(rendered.contains("[默认]"), "{rendered}");
        assert!(rendered.contains("[当前]"), "{rendered}");
        assert!(rendered.contains("[子 agent]"), "{rendered}");
        assert!(rendered.contains("── 操作 ──"), "{rendered}");
        assert!(rendered.contains("+ 新增模型"), "{rendered}");
        assert!(rendered.contains("↑↓ 选择 · Enter 确认 · Esc 取消"), "{rendered}");
    }

    /// 超长模型列表向下移动到末尾动作项时，选中行（含分隔行偏移）仍必须滚进可视区。
    #[test]
    fn session_picker_scrolls_to_keep_bottom_action_visible() {
        use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
        let models = (0..25)
            .map(|i| ModelEntry {
                name: format!("model-{i:02}"),
                provider: ModelProvider::Openai,
                api_url: "https://example.com".into(),
                model: format!("gpt-{i:02}"),
                api_key: "sk-test".into(),
                api_style: None,
                reasoning_effort: None,
                reasoning_capabilities: None,
                context_length: None,
                limits: None,
            })
            .collect();
        let catalog = ModelCatalog {
            models,
            default_model: Some("model-00".into()),
            subagent_model: None,
        };
        let mut picker = ModelPicker::new_session(&catalog, None);
        // 移到最后一项（设置子 agent 模型...）
        for _ in 0..40 {
            picker.move_down();
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let theme = TuiTheme::dark();
        terminal
            .draw(|f| {
                render_model_picker(f, &picker, f.area(), theme);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..20 {
            for x in 0..80 {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(
            rendered.contains("设置子 agent 模型..."),
            "末项应滚动进可视区:\n{rendered}"
        );
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib "session_picker_renders_|session_picker_scrolls_"`
Expected: FAIL (missing marks / separator / hint / scroll offset).

- [ ] **Step 3: Implement `format_picker_item` and update `render_model_picker`**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 中替换 `render_model_picker`：

```rust
fn format_picker_item(kind: ModelPickerKind, item: &PickerItem) -> String {
    match item {
        PickerItem::FollowGlobal => format!("  {FOLLOW_GLOBAL_LABEL}"),
        PickerItem::Action(ModelPickerAction::AddModel) => "  + 新增模型".to_string(),
        PickerItem::Action(ModelPickerAction::OpenSetDefault) => "  设置默认模型...".to_string(),
        PickerItem::Action(ModelPickerAction::OpenSetSubagent) => {
            "  设置子 agent 模型...".to_string()
        }
        PickerItem::Model {
            name,
            provider,
            model,
            is_default,
            is_subagent,
            is_current,
        } => {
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
        ModelPickerKind::Session => "选择模型",
        ModelPickerKind::Default => "选择默认模型",
        ModelPickerKind::Subagent => "选择子 agent 模型",
    };

    let dim = Style::new().fg(theme.fg_faint).add_modifier(Modifier::DIM);
    let selected_style = Style::new().fg(theme.sel_fg).bg(theme.sel_bg);

    // 构造显示行（在模型/跟随项与动作项之间插入不可选分隔行），并记录选中项对应的显示行下标。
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
```

- [ ] **Step 4: Run full `yi-agent` crate tests, clippy, and fmt-check**

Run:
```bash
cd yi-agent-rs
cargo fmt --all
cargo clippy -p yi-agent --all-targets --all-features -- -D warnings
just test-crate yi-agent
```
Expected: 全部 PASS，无新增编译/clippy 警告。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): render model details, marks, separator, and scrolling in picker"
```

---

## Final Verification

所有 Task 完成后在 worktree 内执行：
```bash
cd yi-agent-rs
cargo fmt --all
just ci
```
确认 `just ci` 全绿，再进入合并流程。
