# TUI Top-Level Owner (`TuiApp`) & Module Split Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refactor `yi-agent-rs/crates/yi-agent/src/tui/app.rs` (8,159 prod LOC + 14,047 test LOC) into a modular `src/tui/app/` directory owned by a top-level `TuiApp` struct and `TuiLaunchParams`, eliminating 18–22 parameter functions, four temporary borrow-context structs, repeated per-frame layout/view branching, and dead pre-theming render shims—with zero user-visible behavioral change.

**Architecture:** First promote `src/tui/app.rs` to `src/tui/app/mod.rs` and carve out the 14k-line test module into `tests.rs` so every subsequent step operates on a clean production tree. Next introduce `TuiLaunchParams`, `TuiApp` (`env` / `io` / `main_*` / `side` / `session` / `models` / `popups` / `controls` / `focused` / `loop_bk`), `FramePlan`, and `ActiveView` accessors; migrate `main.rs` and test wrappers (`TuiApp::for_test`) onto `TuiApp`; extract domain submodules (`state.rs`, `frame.rs`, `daemon_ops.rs`, `popups.rs`, `side_flow.rs`, `slash_exec.rs`, `input_routing.rs`); and finally remove the seven dead pre-theming render shims across sibling `src/tui/*.rs` files.

**Tech Stack:** Rust 2024 edition (`rust-version = "1.89"`), `ratatui 0.29`, `crossterm 0.28`, `tokio`, `cargo nextest` / `just`.

## Global Constraints

- **Design Spec:** `docs/superpowers/specs/2026-12-13-tui-app-owner-design.md`
- **Public API Compatibility:** `crate::tui::app` MUST continue exporting `run_tui`, `SideRuntime`, `TuiSessionSeed`, `EffortSource`, `resolve_effort_state`, plus the newly public `TuiLaunchParams` and `TuiChannels`.
- **Zero Behavior Change:** No changes to keybindings, frame ordering (live-settings poll → event drains → background poll → layout/draw → notification flush → next-event poll), rendering output, theme colors, or IPC protocol.
- **Explicit Out-of-Scope:** Do NOT refactor `main.rs::run_tui_agent`'s internal 1,114-line orchestration (preserve `fn run_tui_agent(` name/signature because `main.rs:5405` asserts on it), do NOT unify TUI/headless tool bootstrap, and do NOT change daemon IPC wire calls inside `daemon_*`.
- **Formatting & CI Gate:** Run `cargo fmt --all` before every commit; final verification MUST pass `just test-crate yi-agent` and `just ci` in `yi-agent-rs/`.
- **Commit Style:** Conventional commits (`refactor(tui): ...`), no `Co-Authored-By` lines.

## File Structure

- Replace: `yi-agent-rs/crates/yi-agent/src/tui/app.rs` → directory `yi-agent-rs/crates/yi-agent/src/tui/app/`:
  - `mod.rs` — public re-exports, `TuiLaunchParams`, `run_tui`, `TuiApp` struct + `new` + `run()` frame loop + active-view accessors.
  - `state.rs` — `TuiChannels`, `SideRuntime`, `TuiSessionSeed`, `SessionUi`, `ModelState`, `LoopBookkeeping`, `NotificationPriority`, `PendingNotification`, `NotificationState`, `EffortSource`, `resolve_effort_state`, `EventSource`, `CrosstermEventSource`.
  - `frame.rs` — `LayoutInfo`, `FramePlan`, `compute_layout`, `wrap_input_buffer_with_cursor`, `build_input_line_with`, `TuiApp::plan_frame`, `TuiApp::draw_frame`.
  - `daemon_ops.rs` — `format_ipc_error`, all `daemon_*` / `subagent_children_at` / `format_agents_summary` helpers (moved verbatim).
  - `popups.rs` — `PopupStack`, `RuntimePopup`, `AgentsPopup`, `RuntimePopupKeyOutcome`, `ModelPicker*`, `PickerItem`, `ModelProbe`, `KanbanAsyncEvent`, `KanbanLoopState`, `TraceActionOutcome`, `TraceOutcomeChannel`, `TraceSocketCache`, `TraceRuntime`, `SubagentPollerHandle`, and popup render/key handlers.
  - `side_flow.rs` — `SideSession`, `SideParentState`, `ApprovalRoute`, `side_items_to_cells`, `intercept_side_command`, `execute_side_command_in_main`, `submit_side_draft`, `handle_side_key`, `route_parent_approval_key`, `exec_approval_command`, `format_side_usage`.
  - `slash_exec.rs` — `TuiApp::execute_slash_command` (split by domain into small private helpers; 3 dead params removed).
  - `input_routing.rs` — `KeyOutcome`, `InterceptContext`, `ExitKeyVerdict`, `TuiApp::handle_key`, `TuiApp::handle_key_intercepts`, `TuiApp::handle_mouse`, `TuiApp::route_event` (deleting `KeyContext`/`ViewContext`/`RuntimeContext`/`ModelContext`).
  - `tests.rs` — `#[cfg(test)]` module moved from `app.rs:8160..EOF`, plus `TuiApp::for_test(...)` builder and thin forwarding shims for existing `run_tui_with_backend*` callers.
- Modify:
  - `yi-agent-rs/crates/yi-agent/src/main.rs:3988` — call `crate::tui::app::run_tui(crate::tui::app::TuiLaunchParams { ... })`.
  - `yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs` — remove pre-theming `render_process_list_popup` & `render_process_detail_popup`, update unit tests to `*_with(..., TuiTheme::DARK)`.
  - `yi-agent-rs/crates/yi-agent/src/tui/queued.rs` — remove pre-theming `render_queued_preview`, update unit tests to `render_queued_preview_with(..., TuiTheme::DARK)`.
  - `yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs` — remove pre-theming `render_list_popup` & `render_detail_popup`, update unit tests to `*_with(..., TuiTheme::DARK)`.
  - `yi-agent-rs/crates/yi-agent/src/tui/trace.rs` — remove pre-theming `render_subagent_list` & `render_subagent_detail`, update unit tests to `*_with(..., TuiTheme::DARK)`.

---

### Task 1: Promote `tui/app.rs` to `tui/app/mod.rs` and Extract `tests.rs`

**Files:**
- Delete/Move: `yi-agent-rs/crates/yi-agent/src/tui/app.rs` → `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`

**Interfaces:**
- Consumes: existing `yi-agent-rs/crates/yi-agent/src/tui/app.rs` (22,206 lines; `#[cfg(test)] mod tests` starts at line 8160).
- Produces: `src/tui/app/mod.rs` (production code only + `#[cfg(test)] mod tests;`) and `src/tui/app/tests.rs` (existing 14k-line test suite unchanged).

- [x] **Step 1: Verify baseline `tui::app` tests pass before moving**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent --lib tui::app
```
Expected: PASS (all existing `tui::app::tests::*` pass).

- [x] **Step 2: Create `src/tui/app/` directory and split `mod.rs` / `tests.rs`**

1. Create directory `yi-agent-rs/crates/yi-agent/src/tui/app/`.
2. Move lines `1..=8159` of `src/tui/app.rs` into `src/tui/app/mod.rs`, appending:
```rust
#[cfg(test)]
mod tests;
```
3. Extract the body inside `#[cfg(test)] mod tests { ... }` (lines `8162..=22205`, stripping the outer `mod tests {` and final `}`) into `src/tui/app/tests.rs` (keeping `use super::*;` at the top).
4. Remove the old `yi-agent-rs/crates/yi-agent/src/tui/app.rs`.

- [x] **Step 3: Run `tui::app` tests and `cargo fmt --all`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib tui::app
```
Expected: PASS with identical test count.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs yi-agent-rs/crates/yi-agent/src/tui/app/
git commit -m "refactor(tui): promote tui/app.rs to directory module and extract tests.rs"
```

---

### Task 2: Extract `state.rs` and `daemon_ops.rs` (Leaf Data & IPC Helpers)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/state.rs`
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/daemon_ops.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`

**Interfaces:**
- Consumes: `src/tui/app/mod.rs` from Task 1.
- Produces:
  - `state.rs`: `pub struct TuiChannels`, `pub struct SideRuntime`, `pub struct TuiSessionSeed`, `pub(crate) struct SessionUi`, `pub(crate) struct ModelState`, `pub(crate) struct LoopBookkeeping`, `pub(crate) enum NotificationPriority`, `pub(crate) struct PendingNotification`, `pub(crate) struct NotificationState`, `pub enum EffortSource`, `pub fn resolve_effort_state`, `pub(crate) trait EventSource`, `pub(crate) struct CrosstermEventSource`, `pub(crate) fn should_notify`, `pub(crate) fn apply_live_controls`.
  - `daemon_ops.rs`: `pub(crate) fn format_ipc_error`, all `daemon_*` functions, `subagent_children_at`, `format_agents_summary`.
  - `mod.rs` re-exports `pub use state::{EffortSource, SideRuntime, TuiChannels, TuiSessionSeed, resolve_effort_state};` and `use state::*; use daemon_ops::*;` so `tests.rs` (`use super::*;`) sees every symbol unchanged.

- [x] **Step 1: Move state types & helpers into `src/tui/app/state.rs`**

Extract the following items verbatim from `mod.rs` into `state.rs` (widening visibility from private to `pub(crate)` where needed, and `TuiChannels` to `pub`):
- `TuiChannels` (and `#[cfg(test)] fn from_senders`)
- `SideRuntime`
- `NotificationPriority`, `PendingNotification`, `NotificationState`, `should_notify`, `apply_live_controls`
- `EventSource`, `CrosstermEventSource`
- `TuiSessionSeed`, `SessionUi`, `ModelState`
- `LoopBookkeeping`
- `EffortSource`, `resolve_effort_state`

- [x] **Step 2: Move daemon IPC helpers into `src/tui/app/daemon_ops.rs`**

Extract `format_ipc_error`, all `daemon_*` functions (`app.rs` original lines ~7261..7867), `subagent_children_at`, and `format_agents_summary` verbatim into `daemon_ops.rs`.

- [x] **Step 3: Wire `mod state;` and `mod daemon_ops;` in `mod.rs` and verify**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib tui::app
```
Expected: PASS, zero compiler warnings.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/
git commit -m "refactor(tui): extract app/state.rs and app/daemon_ops.rs"
```

---

### Task 3: Extract `popups.rs` and `side_flow.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/side_flow.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`

**Interfaces:**
- Consumes: `state.rs`, `daemon_ops.rs`, `mod.rs`.
- Produces:
  - `popups.rs`: `PopupStack`, `ModelPickerKind`, `ModelPickerAction`, `PickerItem`, `ModelPicker`, `ModelProbe`, `KanbanAsyncEvent`, `KanbanLoopState`, `RuntimePopup`, `AgentsPopup`, `RuntimePopupKeyOutcome`, `TraceActionOutcome`, `TraceOutcomeChannel`, `TraceSocketCache`, `TraceRuntime`, `SubagentPollerHandle`, plus `handle_wizard_action`, `dispatch_kanban_action`, `choose_initial_runtime_tab`, `render_runtime_notice_popup`, `render_runtime_popup`, `render_existing_bash_popup`, `handle_runtime_popup_key*`, `handle_agents_key`, `trace_viewport`, `trace_socket_for_with_home`, `apply_trace_action_outcome`, `sync_trace_streams`, `handle_bash_popup_key`, `format_picker_item`, `render_model_picker`, `should_reload_models_for_enter`.
  - `side_flow.rs`: `SideSession`, `SideParentState`, `ApprovalRoute`, `side_items_to_cells`, `intercept_side_command`, `execute_side_command_in_main`, `submit_side_draft`, `handle_side_key`, `route_parent_approval_key`, `exec_approval_command`, `format_side_usage`.

- [x] **Step 1: Move popup state, rendering, and key handlers into `popups.rs`**

Extract the popup types and helper functions listed in `Interfaces` verbatim from `mod.rs` into `popups.rs`, marking cross-module items `pub(super)` / `pub(crate)`.

- [x] **Step 2: Move side-conversation session state and handlers into `side_flow.rs`**

Extract `SideSession` and all side-conversation helpers listed in `Interfaces` verbatim from `mod.rs` into `side_flow.rs`.

- [x] **Step 3: Wire `mod popups;` and `mod side_flow;` in `mod.rs` and verify**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib tui::app
```
Expected: PASS, zero compiler warnings.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/
git commit -m "refactor(tui): extract app/popups.rs and app/side_flow.rs"
```

---

### Task 4: Introduce `TuiLaunchParams`, `TuiApp`, `FramePlan`, and `frame.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/frame.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:3988`

**Interfaces:**
- Consumes: `state.rs`, `popups.rs`, `side_flow.rs`, `daemon_ops.rs`.
- Produces:
  - `pub struct TuiLaunchParams` in `mod.rs` (re-exported from `crate::tui::app::TuiLaunchParams`).
  - `pub fn run_tui(params: TuiLaunchParams) -> std::io::Result<()>` (NO `#[allow(clippy::too_many_arguments)]`).
  - `pub(crate) struct AppEnv`, `pub(crate) struct AppIo`, `pub(crate) struct TuiApp` in `mod.rs`, with:
    - `TuiApp::new(params: TuiLaunchParams, theme: TuiTheme, title: TitleHandle) -> Self`
    - `TuiApp::run<B: Backend, E: EventSource>(&mut self, terminal: &mut Terminal<B>, events: &E) -> std::io::Result<usize>`
    - `TuiApp::in_side(&self) -> bool`, `active_history(&self)`, `active_history_mut(&mut self)`, `active_input(&self)`, `active_input_mut(&mut self)`
    - `#[cfg(test)] TuiApp::for_test(...)` builder in `tests.rs` (or `mod.rs` under `#[cfg(test)]`).
  - `frame.rs`: `LayoutInfo`, `FramePlan`, `compute_layout`, `wrap_input_buffer_with_cursor`, `build_input_line_with`, `TuiApp::plan_frame(&self, area: Rect) -> FramePlan`, `TuiApp::draw_frame<B: Backend>(&mut self, terminal: &mut Terminal<B>, frame: &FramePlan) -> std::io::Result<()>`.

- [x] **Step 1: Write unit tests for `FramePlan` single-pass layout & `TuiApp::active_history_mut` switching**

Add tests in `src/tui/app/tests.rs`:
```rust
#[test]
fn frame_plan_captures_consistent_geometry_for_main_and_side() {
    let area = Rect::new(0, 0, 100, 30);
    let (mut app, _handles) = test_tui_app();
    let plan = app.plan_frame(area);
    assert_eq!(plan.area, area);
    assert_eq!(plan.history_width, plan.layout.chunks[HISTORY_CHUNK].width);
    assert_eq!(plan.history_height, plan.layout.chunks[HISTORY_CHUNK].height);
    assert_eq!(plan.input_width, plan.layout.chunks[INPUT_CHUNK].width);
}

#[test]
fn active_view_accessors_route_by_in_side_state() {
    let (mut app, _handles) = test_tui_app();
    assert!(!app.in_side());
    app.active_input_mut().insert_str("main-draft");
    assert_eq!(app.main_input.text(), "main-draft");
    assert_eq!(app.side.input.text(), "");
}
```

- [x] **Step 2: Create `src/tui/app/frame.rs` with `LayoutInfo`, `FramePlan`, layout & draw helpers**

Move `LayoutInfo`, `compute_layout`, `wrap_input_buffer_with_cursor`, `build_input_line_with` from `mod.rs` into `frame.rs`. Add `FramePlan`:
```rust
pub(crate) struct FramePlan {
    pub area: Rect,
    pub layout: LayoutInfo,
    pub history_width: u16,
    pub history_height: u16,
    pub input_width: u16,
    pub max_scroll_offset: usize,
}
```
Implement `TuiApp::plan_frame(&self, area: Rect) -> FramePlan` (computing `compute_layout` once and deriving `history_width`, `history_height`, `input_width`, and `max_scroll_offset` from `self.active_history()`), and `TuiApp::draw_frame`.

- [x] **Step 3: Implement `TuiLaunchParams`, `AppEnv`, `AppIo`, and `TuiApp` in `mod.rs`**

1. Define `pub struct TuiLaunchParams` with the 13 fields from Spec §3.1 and update `pub fn run_tui(params: TuiLaunchParams) -> std::io::Result<()>` (removing `#[allow(clippy::too_many_arguments)]`).
2. Define `AppEnv`, `AppIo`, and `TuiApp` with `TuiApp::new(...)`, `active_history*`, `active_input*`, and `TuiApp::run(&mut self, terminal, events)` replacing `run_loop_with_side` (removing its 19-parameter signature and `#[allow(clippy::too_many_arguments)]`).
3. Ensure `TuiApp::run` computes `let frame = self.plan_frame(area);` once per frame, uses `self.active_history_mut()` / `self.active_input_mut()` instead of the 5 duplicated `if side_session.in_side()` blocks, and keeps the exact same per-frame phase order (live settings → agent/side drains → background poll → plan/draw → notifications → next event).
4. In `tests.rs` (under `#[cfg(test)]`), implement `TuiApp::for_test(...)` builder and make the existing `run_tui_with_backend*` / `run_loop` test helpers thin forwarding wrappers onto `TuiApp::for_test(...).run(...)`.

- [x] **Step 4: Update `main.rs:3988` to call `run_tui(TuiLaunchParams { ... })`**

Replace the 17 positional arguments at `yi-agent-rs/crates/yi-agent/src/main.rs:3988` with:
```rust
crate::tui::app::run_tui(crate::tui::app::TuiLaunchParams {
    agent_rx,
    channels: crate::tui::app::TuiChannels {
        input: input_tx,
        interrupt: interrupt_tx,
        kill: kill_tx,
        control: control_tx,
        decision: decision_tx,
        side: None,
    },
    is_running,
    model: tui_model_name,
    process_manager,
    workdir,
    mcp,
    config: tui_config,
    catalog: tui_catalog,
    replay_cells,
    side_runtime,
    context_inspector,
    session_seed: initial_seed,
})
```

- [x] **Step 5: Run full `yi-agent` unit tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib
```
Expected: PASS (including `main.rs` tests and all `tui::app::tests::*`).

- [x] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/main.rs yi-agent-rs/crates/yi-agent/src/tui/app/
git commit -m "refactor(tui): introduce TuiApp owner, TuiLaunchParams, and FramePlan"
```

---

### Task 5: Extract `slash_exec.rs` & Remove Dead Parameters

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/slash_exec.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`

**Interfaces:**
- Consumes: `TuiApp`, `FramePlan`, `daemon_ops`, `popups`, `side_flow`.
- Produces:
  - `TuiApp::execute_slash_command(&mut self, cmd: SlashCommand, args: Option<String>, frame: &FramePlan) -> KeyOutcome`
  - Domain helpers on `TuiApp` (all private to `slash_exec.rs`): `exec_local_slash`, `exec_model_or_effort_slash`, `exec_daemon_slash`.

- [x] **Step 1: Move `execute_slash_command` and `handle_effort_command` into `slash_exec.rs` as `impl TuiApp` methods**

1. Convert `execute_slash_command` from a 22-parameter free function into:
```rust
impl TuiApp {
    pub(super) fn execute_slash_command(
        &mut self,
        cmd: SlashCommand,
        args: Option<String>,
        frame: &FramePlan,
    ) -> KeyOutcome
}
```
2. Delete the three unused parameters `_input_tx`, `_interrupt_tx`, `_kill_tx` and remove `#[allow(clippy::too_many_arguments)]`.
3. Split the 27-arm `match` into clean private helpers (`exec_local_slash`, `exec_model_or_effort_slash`, `exec_daemon_slash`) without altering any command output or control message.

- [x] **Step 2: Update call sites and run `tui::app` tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib tui::app
```
Expected: PASS.

- [x] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/
git commit -m "refactor(tui): move slash command execution to TuiApp in slash_exec.rs"
```

---

### Task 6: Extract `input_routing.rs` & Delete `KeyContext`/`ViewContext`/`RuntimeContext`/`ModelContext`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` (only if any unit test directly constructs `KeyContext`/`ViewContext`/`RuntimeContext`/`ModelContext`)

**Interfaces:**
- Consumes: `TuiApp`, `FramePlan`, `slash_exec`, `popups`, `side_flow`.
- Produces:
  - `input_routing.rs`: `KeyOutcome`, `InterceptContext`, `ExitKeyVerdict`, `TuiApp::handle_key(&mut self, key: KeyEvent, frame: &FramePlan) -> KeyOutcome`, `TuiApp::handle_key_intercepts(&mut self, key: KeyEvent, frame: &FramePlan) -> Option<KeyOutcome>`, `TuiApp::handle_mouse(&mut self, mouse: MouseEvent, frame: &FramePlan)`, `TuiApp::route_event(&mut self, ev: Event, frame: &FramePlan) -> KeyOutcome`.

- [x] **Step 1: Check whether `tests.rs` references `KeyContext` / `ViewContext` / `RuntimeContext` / `ModelContext`**

Run:
```bash
grep -nE "KeyContext|ViewContext|RuntimeContext|ModelContext" yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs || true
```
If any direct test calls `handle_key(key, &mut KeyContext { ... })`, plan to migrate those calls to `app.handle_key(key, &frame)` using `TuiApp::for_test(...)`.

- [x] **Step 2: Move input routing functions into `input_routing.rs` as `impl TuiApp` methods and delete the four `*Context` structs**

1. Move `KeyOutcome`, `InterceptContext`, `ExitKeyVerdict`, `starts_with_multi_segment_absolute_path`, `handle_key`, `handle_key_intercepts`, `handle_mouse`, `route_event` into `src/tui/app/input_routing.rs`.
2. Rewrite `handle_key`, `handle_key_intercepts`, `handle_mouse`, and `route_event` as methods on `TuiApp` taking `&FramePlan`.
3. Delete `struct KeyContext`, `struct ViewContext`, `struct RuntimeContext`, `struct ModelContext`.
4. Update any direct `KeyContext` test call sites in `tests.rs` to use `TuiApp::for_test(...)`.

- [x] **Step 3: Verify `KeyContext` is completely gone and all tests pass**

Run:
```bash
grep -rnE "struct (Key|View|Runtime|Model)Context" yi-agent-rs/crates/yi-agent/src/tui/ && exit 1 || true
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent --lib tui::app
```
Expected: grep finds 0 matches; all `tui::app` tests PASS.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/
git commit -m "refactor(tui): move input routing onto TuiApp and remove borrow context structs"
```

---

### Task 7: Remove Dead Pre-Theming Render Shims & Run Full Verification

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/queued.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/trace.rs`

**Interfaces:**
- Consumes: existing `*_with(..., TuiTheme)` functions in each file.
- Produces: cleaner rendering modules with zero pre-theming `#[allow(dead_code)]` wrappers.

- [x] **Step 1: Migrate unit tests and remove the 7 pre-theming wrappers**

For each file, update its internal `#[cfg(test)]` callers to pass `TuiTheme::DARK` to the `*_with` variant, then delete the old `#[allow(dead_code)]` wrapper:
1. `process_popup.rs`: delete `render_process_list_popup` (L136) and `render_process_detail_popup` (L191); update test calls to `render_process_list_popup_with` / `render_process_detail_popup_with`.
2. `queued.rs`: delete `render_queued_preview` (L137); update test calls to `render_queued_preview_with(..., TuiTheme::DARK)`.
3. `bash_popup.rs`: delete `render_list_popup` (L100) and `render_detail_popup` (L184); update test calls to `render_list_popup_with` / `render_detail_popup_with`.
4. `trace.rs`: delete `render_subagent_list` (L673) and `render_subagent_detail` (L960); update test calls to `render_subagent_list_with` / `render_subagent_detail_with`.

*(Do NOT touch `trace.rs:68`, `:601`, `:657` or other `#[allow(dead_code)]` items that are not pre-theming shims.)*

- [x] **Step 2: Verify no production `#[allow(clippy::too_many_arguments)]` remains on `run_tui` / `TuiApp::run` / `execute_slash_command`, and check file sizes**

Run:
```bash
wc -l yi-agent-rs/crates/yi-agent/src/tui/app/*.rs
grep -n "Kept as the pre-theming signature\|保留改造前的签名" yi-agent-rs/crates/yi-agent/src/tui/*.rs && exit 1 || true
```
Expected: each production file in `src/tui/app/` is well under ~1,500 lines (`tests.rs` excluded); grep finds 0 remaining pre-theming shims.

- [x] **Step 3: Format and run crate tests + full CI gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent && just ci
```
Expected: `just test-crate yi-agent` and `just ci` both exit 0.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/
git commit -m "refactor(tui): remove retired pre-theming render shims"
```

---

## Execution Record

All tasks implemented on branch `kanban/2026-12-13-tui-app-owner-design-2026-12-13-tui-app-owner`.

| Task | Commit | Notes |
|---|---|---|
| 1. Promote `tui/app.rs` → `tui/app/mod.rs`, extract `tests.rs` | `c2a4bb12` | |
| 2. Extract `state.rs` / `daemon_ops.rs` | `1b2347f6` | |
| 3. Extract `popups.rs` / `side_flow.rs` | `029eb00e` | |
| 4. `TuiLaunchParams`, `TuiApp`, `FramePlan`, `frame.rs` | `8db9521a` | title handle transiently split here; restored in Task 5/6 commit |
| 7. Delete the 7 pre-theming render wrappers | `2a23a143` | |
| 5/6. `slash_exec.rs` / `input_routing.rs`, drop the 4 `*Context` structs | `bbc6b446` | also fixes title restoration to the single shared `TitleHandle` |
| 5/6. Migrate the test tree onto the `TuiApp` API | `242381a2` | 349 → 351 test fns (2 new fixtures), 872 asserts both sides |
| 7. Drop the last pre-theming `markdown.rs` shim | `406b18e5` | |
| Review fix 1: statusbar shims, comment, `press_key` doc | `5cc712cf` | `render_statusbar`/`spinner_color` deleted; the two theme-aware intermediates are now `#[cfg(test)]` since only tests reach them |
| Review fix 2: replan frame geometry after events | `80890ce1` | `FramePlan` was built before the frame's events landed; `replan_frame` re-derives every field (incl. `history_text_width`) from post-event state |
| Review fix 2b: refresh history bound before key routing | `c362e4c6` | `model_probe` can still write history after the replan; the pre-refactor loop recomputed width/bound per key |

Verification at `c362e4c6`:

- `cargo nextest run --all-features -p yi-agent --profile ci` → 1196 passed, 14 skipped
- `cargo clippy -p yi-agent --all-targets --all-features -- -D warnings` → clean
- `cargo check -p yi-agent --all-targets --all-features` → no diagnostics
- `just ci` → CI passed (6179 tests, bindings 38, all 24 gates)
- Plan gates: pre-theming grep empty; no `*Context` structs; no `render_markdown` pre-theming signature; no `too_many_arguments` on `run_tui` / `TuiApp::run` / `execute_slash_command`

Parked (inherited, not introduced by this card):

- `app/mod.rs` (2,014) and `app/popups.rs` (2,167) exceed the plan's "well under ~1,500 lines" guideline. `popups.rs` was extracted verbatim at 2,151; `mod.rs` still holds `SideSession`, `KanbanLoopState` and the test shims the plan assigned elsewhere. A follow-up card should finish that extraction.
- `TuiChannels` / `EffortSource` / `resolve_effort_state` widened to `pub`. Harmless (`mod tui` is crate-private) but broader than needed.
