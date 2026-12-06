# TUI 看板功能 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `yi-agent` TUI 中新增交互式项目看板（作为 `Ctrl+P` 运行时弹窗的第 4 个标签页 `Kanban`）和 `/kanban` 斜杠命令（`list` / `on` / `off` / `merge` / `merge-cancel` / `merge-recover`），支持在线走 `plugin.query` socket、离线自动降级只读本地 `board.json`。

**Architecture:** 沿用 `tui/trace.rs` 与 `tui/process_popup.rs` 的分层模式：新增 `tui/kanban_client.rs` 负责所有 Unix socket 与磁盘 I/O 及快照归一化；新增 `tui/kanban_popup.rs` 负责零 I/O 的状态机与 ratatui 渲染（宽屏 4 列 / 窄屏单列切换、卡片详情、合并与恢复确认）；`tui/slash.rs` 与 `tui/app.rs` 接入 `RuntimeTab::Kanban`、`SlashCommand::Kanban` 与基于 `spawn_blocking` 的异步通道，确保不阻塞 30Hz 事件循环。

**Tech Stack:** Rust (`ratatui`, `crossterm`, `tokio`, `serde_json`), `yi-agent-supervisors::query_client`, `yi-agent-kanban-core`, `yi-agent-kanban-ipc`.

## Global Constraints

- 所有代码改动位于 `yi-agent-rs/crates/yi-agent/`，不得修改 `yi-agent-kanban-core`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 或桌面端组件。
- 只读操作（打开/切换 Kanban 标签页、刷新、`/kanban list`）绝不创建 `.yi-agent/` 目录或改写 `<workdir>/.yi-agent/preferences.json`（既有测试 `the TUI must never rewrite <workdir>/.yi-agent/preferences.json` 必须保持通过）。
- 仅在用户显式触发开关切换（`/kanban on|off` 或弹窗内按 `t`）时才写项目开关。
- 所有 socket 与磁盘 I/O 在弹窗交互路径上必须经 `tokio::task::spawn_blocking` 异步执行，禁止在 30Hz 主事件循环同步阻塞。
- 弹窗打开期间 `Ctrl+Q` 仍必须全局直接退出。
- 提交前必须执行 `cargo fmt --all` 并确保 `just test-crate yi-agent` 通过；收尾前跑 `just ci`。
- 完成后同步更新 `docs/project-management/` 中对应模块进度。

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml` — 将 `yi-agent-kanban-core` 与 `yi-agent-kanban-ipc` 从 `[dev-dependencies]` 提升到 `[dependencies]`。
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` — 导出 `pub mod kanban_client;` 和 `pub mod kanban_popup;`。
- Create: `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs` — 在线 `plugin.query` 查询 + 离线 `board.json` / `preferences.json` 降级读取 + 写操作封装（开关、合并请求/取消/恢复）+ 统一快照结构与四列归类/排序逻辑。
- Create: `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs` — 零 I/O 的 `KanbanPopup` 状态机、按键处理、宽屏 4 列 / 窄屏单列渲染、卡片详情页与合并/恢复确认渲染。
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs` — `RuntimeTab` 新增 `Kanban` 变体，循环顺序更新为 `BashTasks -> Processes -> Agents -> Kanban -> BashTasks`。
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` — `SlashCommand` 新增 `Kanban` 变体，提供 `KanbanSlashAction` 解析、用法文案与 `/kanban list` 摘要格式化。
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs` — 接入 `RuntimePopup::Kanban`、异步刷新/操作 channel、每 3 秒自动轮询、`/kanban` 斜杠命令路由与集成测试。

---

### Task 1: 依赖升级与看板数据客户端（`tui/kanban_client.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml:15-35,85-95`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs:1-24`
- Create: `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs`

**Interfaces:**
- Consumes:
  - `yi_agent_supervisors::query_client::{query, QueryError}`
  - `yi_agent_kanban_ipc::server::socket_path(state_dir: &Path) -> Result<PathBuf, SocketPathError>`
  - `yi_agent_kanban_core::board::Board`
  - `yi_agent_kanban_core::card::{Card, CardKind, CardState}`
  - `yi_agent_kanban_core::layout::{global_preferences_path, project_preferences_path}`
  - `yi_agent_kanban_core::switch::{SwitchValue, read_layer, resolve, write_layer}`
- Produces:
  - `pub const DONE_COLLAPSED_LIMIT: usize = 10;`
  - `pub enum BoardMode { Online, OfflineReadOnly { reason: String }, EmptyNoBoard }`
  - `pub enum KanbanColumn { Queued, Doing, NeedDecision, Done }` (`ALL: [KanbanColumn; 4]`, `title(&self) -> &'static str`, `from_state(state: &str) -> Self`)
  - `pub struct KanbanCardView { ... }` (含 `id`, `title`, `state`, `column`, `kind`, `spec_path`, `plan_path`, `workdir`, `thread_id`, `origin_thread_id`, `source_ref`, `base_ref`, `origin_card`, `detail`, `enqueued_at`, `terminal_at`, `merge_queued_at`, `observed_at`, `last_alive_at`, `stale`, `merging`, `merge_queue_position`)
  - `pub struct MergeBlockInfo { pub card_id: String, pub action_id: Option<String>, pub reason: String, pub phase: Option<String> }`
  - `pub struct KanbanBoardSnapshot { pub mode: BoardMode, pub switch_enabled: bool, pub switch_scope: String, pub cards: Vec<KanbanCardView>, pub merge_block: Option<MergeBlockInfo>, pub parse_warning: Option<String> }`
  - `impl KanbanBoardSnapshot`: `cards_in(&self, col: KanbanColumn, show_all_done: bool) -> Vec<&KanbanCardView>`, `total_in(&self, col: KanbanColumn) -> usize`, `hidden_done_count(&self, show_all_done: bool) -> usize`, `find_card(&self, id: &str) -> Option<&KanbanCardView>`
  - `pub fn state_dir_for(workdir: &Path) -> PathBuf`
  - `pub fn fetch_board(workdir: &Path) -> KanbanBoardSnapshot`
  - `pub fn set_project_switch(workdir: &Path, enabled: bool) -> Result<String, String>`
  - `pub fn request_merge(workdir: &Path, card_id: &str) -> Result<String, String>`
  - `pub fn cancel_merge(workdir: &Path, card_id: &str) -> Result<String, String>`
  - `pub fn recover_merge(workdir: &Path, card_id: &str, action_id: &str, target_state: Option<&str>) -> Result<String, String>`

- [ ] **Step 1: 升级 `Cargo.toml` 依赖并声明模块**

修改 `yi-agent-rs/crates/yi-agent/Cargo.toml`：将 `yi-agent-kanban-core = { path = "../yi-agent-kanban-core" }` 和 `yi-agent-kanban-ipc = { path = "../yi-agent-kanban-ipc" }` 从 `[dev-dependencies]` 移至 `[dependencies]`（保留 `yi-agent-kanban-runner` 相邻位置），同时确保 `chrono = { workspace = true }` 如果在 `kanban_client.rs` 用不到则留在 `[dev-dependencies]`。

修改 `yi-agent-rs/crates/yi-agent/src/tui/mod.rs`：按字母序加入：
```rust
pub mod kanban_client;
```

- [ ] **Step 2: 编写 `kanban_client.rs` 骨架与失败单测**

创建 `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs`，先写核心数据结构、未实现 stub，以及以下单元测试：
1. `column_mapping_matches_desktop_rules`：验证全部 9 种状态串（`pre_queued` / `queued` -> `Queued`；`running` / `merge_queued` / 未知串 -> `Doing`；`needs_you` / `awaiting_merge` -> `NeedDecision`；`done` / `failed` / `cancelled` -> `Done`）。
2. `fetch_board_reads_online_socket_and_sorts_done_newest_first`：用临时目录 + 真实 `UnixListener`（绑定在 `socket_path(&state_dir)`）返回 `board/list`（含 `archived: true` 卡、多张 `done` 卡、`merge_attempt` with `phase: "uncertain"`）和 `board/readSwitch`，断言返回 `BoardMode::Online`、已归档卡被过滤、`Done` 列按 `terminal_at ?? enqueued_at` 倒序、`merge_block` 解析正确。
3. `fetch_board_falls_back_to_offline_board_json_without_mutating_preferences`：无 socket、本地写一份有效 `board.json`，断言返回 `BoardMode::OfflineReadOnly`、卡片正确读取、且 `<workdir>/.yi-agent/preferences.json` 不被创建。
4. `fetch_board_returns_empty_no_board_when_missing`：空临时目录，断言返回 `BoardMode::EmptyNoBoard`，且不创建 `.yi-agent/`。
5. `fetch_board_handles_corrupt_board_json_safely`：无 socket、本地写损坏 JSON，断言不 panic、返回空卡片且 `parse_warning.is_some()`。
6. `offline_merge_commands_return_clear_error_and_switch_writes_project_layer`：无 socket 时，断言 `request_merge` / `cancel_merge` / `recover_merge` 返回含「看板服务未运行」的 `Err`；`set_project_switch(workdir, false)` 写入 `<workdir>/.yi-agent/preferences.json` 并返回 `Ok`。
7. `online_write_commands_send_expected_plugin_query_frames`：用临时 `UnixListener` 验证 `set_project_switch`、`request_merge`、`cancel_merge`、`recover_merge` 发出的 `plugin.query` JSON 方法名与参数键名正确。

- [ ] **Step 3: 运行单测确认编译失败 / 测试失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::kanban_client::tests`
Expected: FAIL（stub 未实现）

- [ ] **Step 4: 实现 `tui/kanban_client.rs`**

实现细节：
- `QUERY_TIMEOUT = Duration::from_millis(1500)`。
- `state_dir_for(workdir)` 返回 `workdir.join(".yi-agent").join("superpowers-kanban")`。
- 在线读板：调 `yi_agent_kanban_ipc::server::socket_path(&state_dir)` 得到 socket 路径，先发 `board/list`（params `{}`），成功后再发 `board/readSwitch`（params `{}`，失败时回退本地 `read_switch_offline`）。
- 解析 `board/list` 的 `cards` 数组：过滤 `archived == true`，按 `title` -> `spec_path` 文件名 -> `id` 计算标题，读取 `state`、`kind`、`spec_path`、`plan_path`、`workdir`、`thread_id`、`origin_thread_id`、`source`、`base`、`origin_card`、`detail`、`enqueued_at`、`terminal_at`、`merge_queued_at`、`observed_at`、`last_alive_at`、`stale`、`merging`、`merge_queue_position`。
- 解析 `merge_block`：检查 `merge_attempt` 对象（若 `phase == "uncertain"` 或非空且有 `reason`）或顶层 `merge_blocked_reason` 字符串，生成 `MergeBlockInfo`。
- 离线读板：检查 `state_dir.join("board.json")` 是否存在；不存在返回 `BoardMode::EmptyNoBoard`；存在则 `serde_json::from_str::<Board>`，解析失败设 `parse_warning`，成功则遍历 `board.visible()` 映射为 `KanbanCardView`（状态名用 `serde_json::to_value(card.state)` 转成 snake_case 字符串，确保与在线格式完全一致）。
- `cards_in(col, show_all_done)`：`Done` 列按 `terminal_at.as_deref().or(enqueued_at.as_deref())` 倒序排列，当 `!show_all_done` 时截断到 `DONE_COLLAPSED_LIMIT`（10）；其余 3 列保持原序。
- 写操作：
  - `set_project_switch(workdir, enabled)`：先尝试在线调 `board/writeSwitch`（`{"scope":"project","value":"on"|"off"}`）；若遇 `QueryError::Connect` 则调用 `yi_agent_kanban_core::switch::write_layer(&project_preferences_path(&state_dir), if enabled { SwitchValue::On } else { SwitchValue::Off })`。
  - `request_merge` 调 `merge_request`（`{"card_id": card_id}`），解析 `status: "queued"` + `position` 或 `status: "denied"` + `reason`。
  - `cancel_merge` 调 `merge_cancel`（`{"card_id": card_id}`）。
  - `recover_merge` 调 `merge_recover`（`{"card_id": card_id, "action_id": action_id, "target_state": ...}`）。
  - 以上三个合并操作若遇 `QueryError::Connect` 统一返回 `Err("看板服务未运行，请先启动项目 daemon 后再试".to_string())`。

- [ ] **Step 5: 运行单测确认全绿并提交**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::kanban_client::tests`
Expected: PASS（7/7 通过）

```bash
git add yi-agent-rs/crates/yi-agent/Cargo.toml yi-agent-rs/crates/yi-agent/src/tui/mod.rs yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs
git commit -m "feat(tui): add kanban client with online socket and offline board fallback"
```

---

### Task 2: 看板交互状态机与 ratatui 渲染（`tui/kanban_popup.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs:1-25`
- Create: `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs`

**Interfaces:**
- Consumes:
  - `crate::tui::kanban_client::{BoardMode, DONE_COLLAPSED_LIMIT, KanbanBoardSnapshot, KanbanCardView, KanbanColumn, MergeBlockInfo}`
  - `crate::tui::theme::TuiTheme`
- Produces:
  - `pub enum KanbanAction { Refresh, ToggleSwitch { target_enabled: bool }, MergeRequest { card_id: String }, MergeCancel { card_id: String }, MergeRecover { card_id: String, action_id: String, target_state: Option<String> } }`
  - `pub enum KanbanKeyResult { Handled, Close, SwitchTab, Action(KanbanAction) }`
  - `pub struct KanbanPopup { ... }`
  - `impl KanbanPopup`:
    - `pub fn new_loading() -> Self`
    - `pub fn apply_snapshot(&mut self, snapshot: KanbanBoardSnapshot)`
    - `pub fn set_status(&mut self, message: String)`
    - `pub fn set_loading(&mut self, loading: bool)`
    - `pub fn handle_key(&mut self, key: KeyEvent) -> KanbanKeyResult`
    - `pub fn is_detail_open(&self) -> bool`
  - `pub fn render_kanban_popup_with(f: &mut Frame<'_>, popup: &KanbanPopup, area: Rect, theme: TuiTheme)`

- [ ] **Step 1: 在 `tui/mod.rs` 声明 `kanban_popup` 并编写失败单测**

在 `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` 加入 `pub mod kanban_popup;`。

创建 `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs`，先写结构骨架和以下单元测试：
1. `wide_layout_renders_four_columns_and_status_bar`：使用 `TestBackend::new(120, 30)` 渲染含 4 列卡片的快照，断言缓冲区包含 `排队中`、`进行中`、`待处理`、`已完成`、`[在线]` 和卡片标题。
2. `narrow_layout_renders_single_active_column_and_switches_on_arrows`：使用 `TestBackend::new(80, 24)` 渲染，断言初始展示 `排队中` 列卡片，按 `→` / `l` 后切换展示 `进行中` 列卡片。
3. `board_navigation_and_detail_view_roundtrip`：按 `↓` 选第 2 张卡，按 `Enter` 进入详情页（断言渲染包含 `spec_path` / `workdir` / `detail`），按 `j`/`k` 滚动，按 `Esc` 返回 Board 视图，再按 `Esc` 返回 `KanbanKeyResult::Close`。
4. `merge_confirm_flow_for_awaiting_merge_and_merge_queued`：选中 `awaiting_merge` 卡按 `m` 进入确认态，按 `n` 取消；再按 `m` -> `y` 返回 `KanbanKeyResult::Action(KanbanAction::MergeRequest { .. })`。对 `merge_queued` 卡按 `m` -> `y` 返回 `MergeCancel`。对 `queued` 卡按 `m` 不进确认态并在底栏设置不可合并提示。
5. `merge_recover_confirm_flow_with_target_state`：存在 `merge_block` 且在线时，按 `R` 进入恢复确认，按 `1` 返回 `MergeRecover { target_state: Some("done") }`，按 `2` 返回 `Some("needs_you")`，按 `Esc` 取消。
6. `toggle_done_expansion_with_a_key`：放入 12 张 `Done` 卡，初始只渲染 10 张并提示 `还有 2 张`，按 `a` 后全部 12 张可见。
7. `apply_snapshot_preserves_selected_card_id_across_column_move_and_clamps_on_removal`：刷新快照时若选中卡片从 `Queued` 移到 `Doing`，焦点自动跟随到 `Doing` 列该卡；若该卡被移除，停在当前列且索引安全钳位不越界。
8. `tab_in_board_returns_switch_tab_and_in_detail_is_ignored`：验证 Board 视图按 `Tab` 返回 `KanbanKeyResult::SwitchTab`，详情视图按 `Tab` 不切走标签页。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::kanban_popup::tests`
Expected: FAIL

- [ ] **Step 3: 实现 `tui/kanban_popup.rs`**

核心结构与行为：
- `KanbanView`: `Board` | `Detail { card_id: String, scroll: usize }`
- `PendingConfirm`:
  - `MergeRequest { card_id: String }`
  - `MergeCancel { card_id: String }`
  - `MergeRecover { card_id: String, action_id: String }`
- `KanbanPopup` 字段：`snapshot: Option<KanbanBoardSnapshot>`、`loading: bool`、`active_col: usize`（0..4）、`col_selected: [usize; 4]`、`show_all_done: bool`、`view: KanbanView`、`confirm: Option<PendingConfirm>`、`status: Option<String>`。
- 宽窄屏阈值：`const WIDE_LAYOUT_MIN_WIDTH: u16 = 100;`
- 渲染分区（纵向 `Layout::vertical`）：
  1. 顶栏 1 行：模式标签（`[在线]` / `[只读离线]` / `[未初始化]` / `[加载中]`）+ 开关状态 + 四列汇总。
  2. 可选警示条（若 `merge_block.is_some()` 或 `parse_warning.is_some()`，占 1-2 行，使用 `theme.warn` / `theme.danger`）。
  3. 主体区（`Constraint::Min(5)`）：
     - `Board` 视图：宽屏 4 个 `Constraint::Ratio(1, 4)` 并排；窄屏上方 1 行列标签条 + 下方当前列卡片列表。每张卡片带状态徽标（`[待合并]` `[合并中]` `[合并#N]` `[需处理]` `[失联]` `[预排队]` `[失败]` `[完成]`）+ 标题截断。
     - `Detail` 视图：格式化卡片全部字段，支持 `Paragraph::scroll((scroll as u16, 0))`。
  4. 底栏 1 行：优先展示确认提示（`PendingConfirm`）> 最近操作反馈（`status`）> 快捷键提示（`←/→ 切列  ↑/↓ 选择  Enter 详情  m 合并  t 开关  r 刷新  Tab 切页  q 关闭`）。
- 整体先渲染 `Clear` 和带标题 `kanban (Tab 切页, q 关闭)` + `bg(theme.bg_raised)` 的外层 `Block`。

- [ ] **Step 4: 运行单测确认全绿并提交**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::kanban_popup::tests`
Expected: PASS（8/8 通过）

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/mod.rs yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs
git commit -m "feat(tui): add interactive kanban popup state machine and renderer"
```

---

### Task 3: 扩展 `RuntimeTab` 与 `/kanban` 斜杠命令（`process_popup.rs` + `slash.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs:8-48`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs:18-175`

**Interfaces:**
- Consumes:
  - `crate::tui::kanban_client::{BoardMode, KanbanBoardSnapshot, KanbanColumn}`
- Produces:
  - `RuntimeTab::Kanban`（`Agents.next() == Kanban`, `Kanban.next() == BashTasks`）
  - `SlashCommand::Kanban`（name `"kanban"`, description `"查看或控制项目看板"`, usage `Some("[list [--all]|on|off|merge <id>|merge-cancel <id>|merge-recover <id> <action-id> [done|needs_you]]")`）
  - `pub enum KanbanSlashAction { OpenPopup, List { show_all: bool }, Switch(bool), MergeRequest { card_id: String }, MergeCancel { card_id: String }, MergeRecover { card_id: String, action_id: String, target_state: Option<String> } }`
  - `pub fn parse_kanban_args(raw: &str) -> Result<KanbanSlashAction, String>`
  - `pub fn render_kanban_list_summary(snapshot: &KanbanBoardSnapshot, show_all: bool) -> String`

- [ ] **Step 1: 为 `slash.rs` 和 `process_popup.rs` 编写失败单测**

在 `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` 的测试模块新增测试：
1. `kanban_command_registered_in_catalog_and_help`：断言 `SlashCommand::from_name("kanban") == Some(SlashCommand::Kanban)`、`SlashCommand::completable().contains(&SlashCommand::Kanban)`、`help_text(Some("kanban"))` 包含 `/kanban`。
2. `parse_kanban_args_covers_all_subcommands_and_errors`：验证：
   - `""` / `"   "` -> `Ok(KanbanSlashAction::OpenPopup)`
   - `"list"` -> `Ok(List { show_all: false })`
   - `"list --all"` -> `Ok(List { show_all: true })`
   - `"on"` -> `Ok(Switch(true))`
   - `"off"` -> `Ok(Switch(false))`
   - `"merge card-1"` -> `Ok(MergeRequest { card_id: "card-1" })`
   - `"merge-cancel card-1"` -> `Ok(MergeCancel { card_id: "card-1" })`
   - `"merge-recover card-1 act-1 done"` -> `Ok(MergeRecover { card_id: "card-1", action_id: "act-1", target_state: Some("done") })`
   - `"merge-recover card-1 act-1"` -> `Ok(MergeRecover { card_id: "card-1", action_id: "act-1", target_state: None })`
   - `"merge"` / `"merge-recover card-1 act-1 invalid"` / `"unknown"` -> `Err(...)`（含用法说明）。
3. `render_kanban_list_summary_formats_columns_counts_and_merge_block`：传入测试快照，断言输出包含模式、开关状态、四列标题、卡片 id/标题、以及 `merge_block` 警示。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::slash::tests::kanban`
Expected: FAIL

- [ ] **Step 3: 实现 `RuntimeTab::Kanban` 与 `SlashCommand::Kanban`**

1. 在 `yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs`：
   - `RuntimeTab` 增加 `Kanban` 变体。
   - `RuntimeTab::next`: `BashTasks -> Processes -> Agents -> Kanban -> BashTasks`。
2. 在 `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`：
   - `SlashCommand` 增加 `Kanban` 变体；`control_spec()` 返回 `None`；`name()` 返回 `"kanban"`；`description()` 返回 `"查看或控制项目看板"`；`argument_usage()` 返回 `Some("[list [--all]|on|off|merge <id>|merge-cancel <id>|merge-recover <id> <action-id> [done|needs_you]]")`；加入 `all()`。
   - 实现 `KanbanSlashAction`、`parse_kanban_args`、`render_kanban_list_summary`（Markdown 友好格式，便于 `HistoryCell::Markdown` 渲染）。

- [ ] **Step 4: 检查 `app.rs` 编译匹配（若穷尽 match 报错则先加临时占位或留在 Task 4 一起过）并运行 `slash` 单测**

注：由于 `RuntimeTab` 和 `SlashCommand` 在 `app.rs` 有穷尽 `match`，先在 `app.rs` 补齐最小编译分支或直接进入 Task 4 前先跑 `cargo test -p yi-agent --lib tui::slash::tests::kanban` 验证；为了保证每个 commit 都能独立编译通过，在 Task 3 中把 `app.rs` 里因新增枚举变体导致的最小编译分支同步补上（完整行为在 Task 4 接入），或将 Task 3 保持自包含可编译。

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::slash::tests`
Expected: PASS

- [ ] **Step 5: 提交 Task 3**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs yi-agent-rs/crates/yi-agent/src/tui/slash.rs yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): add RuntimeTab::Kanban and /kanban slash command parser"
```

---

### Task 4: 接入 `tui/app.rs` 事件循环、异步刷新与端到端集成测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes:
  - `super::kanban_client::{KanbanBoardSnapshot, cancel_merge, fetch_board, recover_merge, request_merge, set_project_switch}`
  - `super::kanban_popup::{KanbanAction, KanbanKeyResult, KanbanPopup, render_kanban_popup_with}`
  - `super::slash::{KanbanSlashAction, parse_kanban_args, render_kanban_list_summary}`
- Produces:
  - 完整的 TUI 运行时弹窗 Kanban 标签页（含每 3 秒自动刷新、异步操作执行与过期结果丢弃）
  - 完整的 `/kanban` 斜杠命令执行路径

- [ ] **Step 1: 编写 `app.rs` 集成测试**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 测试区更新/新增：
1. 更新既有 `RuntimeTab` 循环测试（`app.rs:11671` 附近）：断言 `BashTasks -> Processes -> Agents -> Kanban -> BashTasks`。
2. 新增 `slash_kanban_without_args_opens_kanban_tab`：输入 `/kanban` 回车，断言 `runtime_popup` 切到 `RuntimePopup::Kanban(_)`。
3. 新增 `slash_kanban_list_renders_offline_summary_in_history`：在临时 `workdir` 写入 `board.json`，执行 `/kanban list`，断言对话历史出现卡片标题和离线提示，且 `preferences.json` 未被创建。
4. 新增 `slash_kanban_on_off_writes_project_preferences`：在临时 `workdir` 执行 `/kanban off` 再执行 `/kanban on`，断言对话历史出现状态反馈且 `preferences.json` 对应更新。
5. 新增 `kanban_popup_allows_ctrl_q_global_quit`：在 `RuntimePopup::Kanban` 打开状态下发送 `Ctrl+Q`，断言主循环干净退出而不被弹窗吞掉。

- [ ] **Step 2: 实现 `app.rs` 集成逻辑**

具体改动点：
1. **异步结果通道与轮询状态**：
   ```rust
   enum KanbanAsyncEvent {
       Snapshot { generation: u64, snapshot: KanbanBoardSnapshot },
       ActionResult { generation: u64, result: Result<String, String> },
   }
   ```
   在 `run_loop` 中持有：
   - `kanban_tx: tokio::sync::mpsc::UnboundedSender<KanbanAsyncEvent>` / `kanban_rx`
   - `kanban_generation: u64`（每次打开/切换/关闭递增，丢弃过期回调）
   - `kanban_last_poll: Option<std::time::Instant>`（仅当 `matches!(runtime_popup, RuntimePopup::Kanban(_))` 且距上次超过 3 秒时触发后台 `spawn_blocking(fetch_board)`）。
2. **`RuntimePopup::Kanban(Box<KanbanPopup>)`**：
   - `switch_tab` 切到 `RuntimeTab::Kanban` 时创建 `KanbanPopup::new_loading()`，递增 `kanban_generation` 并立即派发一次 `spawn_blocking` 拉取快照。
   - `render_runtime_popup` 分支调用 `render_kanban_popup_with(f, kanban, area, theme)`。
   - `handle_runtime_popup_key` 分支调用 `kanban.handle_key(key)`：
     - `Close` -> `*runtime_popup = RuntimePopup::None`
     - `SwitchTab` -> `switch_runtime_tab(...)`
     - `Action(action)` -> 将 `action` 交给 `dispatch_kanban_action(action, workdir, generation, kanban_tx)` 在 `spawn_blocking` 中执行；写操作完成后自动顺手再拉一次快照刷新界面。
3. **`KeyOutcome::OpenKanban`**：
   - 在 `handle_slash_command` 的 `SlashCommand::Kanban` 分支调用 `parse_kanban_args`：
     - `OpenPopup` -> 返回 `KeyOutcome::OpenKanban`，由调用方打开 `RuntimePopup::Kanban(Box::new(KanbanPopup::new_loading()))` 并触发刷新。
     - `List { show_all }` -> `fetch_board(workdir)` + `render_kanban_list_summary(&snapshot, show_all)` 推入 `HistoryCell::Markdown`。
     - `Switch(enabled)` -> `set_project_switch(workdir, enabled)` 推入 `HistoryCell::Separator`。
     - `MergeRequest` / `MergeCancel` / `MergeRecover` -> 调用对应 `kanban_client` 函数，结果推入 `HistoryCell::Separator`。
     - `Err(usage)` -> 推入 `HistoryCell::Separator`。
4. **每帧排空 `kanban_rx`**：
   - 在 `run_loop` 每轮用 `try_recv()` 收取 `KanbanAsyncEvent`；仅当 `generation == kanban_generation` 且当前仍为 `RuntimePopup::Kanban(popup)` 时调用 `popup.apply_snapshot(snapshot)` 或 `popup.set_status(msg)`。

- [ ] **Step 3: 运行 `yi-agent` 全部单测与格式检查**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib tui::
```
Expected: PASS（含新增测试与既有 `preferences.json` 不被改写回归测试）

- [ ] **Step 4: 更新项目进度文档并提交**

检查 `docs/project-management/` 下 TUI 对应模块文件与 `docs/project-management/README.md`，补充 TUI 看板功能条目与可验证完成判据（代码位置与测试命令）。

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs docs/project-management/
git commit -m "feat(tui): wire kanban popup tab and /kanban slash commands"
```

---

### Task 5: 全量门禁验证

**Files:**
- Verify only（无新增业务改动）

- [ ] **Step 1: 运行 `just ci` 验证全部门禁**

Run: `cd yi-agent-rs && just ci`
Expected: PASS（24 道门禁全绿，含 `fmt-check`、`lint`、`test`、`build`、`msrv-check` 等）

- [ ] **Step 2: 如有 clippy/fmt 告警，修复并补提交**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS
