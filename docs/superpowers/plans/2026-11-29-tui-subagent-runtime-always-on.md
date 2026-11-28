# TUI Subagent Runtime Always-On Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove all TUI-side configuration for the local subagent runtime (preference file handling, startup modal dialog, `/runtime` slash command, `/config` entry) and attach the local subagent runtime unconditionally on TUI launch.

**Architecture:** Delete `tui/runtime_prefs.rs` and the `RuntimeStartupIntent` / `RuntimeStartupChoice` channel handshake between `main.rs` and `tui/app.rs`. In `main.rs`, the async TUI driver task invokes `attach_tui_runtime` directly once before entering its `tokio::select!` loop while `run_tui` renders immediately with no modal prompt. Existing attach-failure degradation (`AgentEvent::SubagentRuntimeUnavailable`), headless `--subagents` gating, and unrelated keys in `<workdir>/.yi-agent/preferences.json` remain untouched.

**Tech Stack:** Rust (`yi-agent` crate, `tokio`, `ratatui`, `crossterm`), `cargo nextest` / `cargo test`, `just ci`.

## Global Constraints

- Never edit or commit directly on `main`; work inside a git worktree on a dedicated branch.
- Run `cargo fmt --all` (in `yi-agent-rs/`) before committing.
- Verify `just ci` passes in `yi-agent-rs/` before declaring completion.
- Preserve `AgentEvent::SubagentRuntimeUnavailable` degradation flow (`runtime_notice_popup`, `runtime_restart_notice`).
- Preserve headless `yi-agent run --subagents` gating.
- Never touch or rewrite `<workdir>/.yi-agent/preferences.json` from the TUI; legacy `subagent_runtime` keys (including `"never"`) must be ignored without modifying the file.
- Update `docs/guide.md` and `docs/project-management/yi-agent-tui.md` in the same PR/branch.

---

## File Map

- Delete: `yi-agent-rs/crates/yi-agent/src/tui/runtime_prefs.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` — drop `pub mod runtime_prefs;`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/subagents.rs` — remove `RuntimeStartupChoice` and `RuntimeStartupIntent`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` — remove `SlashCommand::Runtime`, `RuntimeAction`, `parse_runtime_args`, `TuiConfigSnapshot::{runtime_preference, runtime_preference_path}`, and update `/config` rendering and tests
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs` — remove `runtime_intent`, `runtime_choice_tx`, `runtime_notice_pending`, `runtime_prompt_lines`, `persist_runtime_choice`, prompt rendering/key handling, `SlashCommand::Runtime` arm, and update/replace related tests
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs` — remove `startup_intent_for`, `runtime_choice_tx`/`runtime_choice_rx`, `DriverInput::RuntimeChoice`, `runtime_preference*` snapshot fields; attach TUI runtime directly before driver `loop`; update unit tests
- Modify: `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs` — remove `{"subagent_runtime":"always"}` setup
- Modify: `yi-agent-rs/crates/yi-agent/tests/frontend_runtime_lease.rs` — remove `{"subagent_runtime":"always"}` setup and add assertion that legacy `{"subagent_runtime":"never"}` is ignored without modifying the file
- Modify: `docs/guide.md` — remove `/runtime` references
- Modify: `docs/project-management/yi-agent-tui.md` — update slash command list/count and note always-on TUI subagent runtime

---

### Task 1: Remove `/runtime` command and `subagent runtime` config display from `tui/slash.rs` and `tui/runtime_prefs.rs`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent/src/tui/runtime_prefs.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/subagents.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`

**Interfaces:**
- Produces:
  - `SlashCommand` without `Runtime` variant (`SlashCommand::from_name("runtime") == None`).
  - `TuiConfigSnapshot` without `runtime_preference` or `runtime_preference_path` fields.
  - `tui/subagents.rs` without `RuntimeStartupChoice` or `RuntimeStartupIntent`.

- [ ] **Step 1: Delete `runtime_prefs.rs` and remove its export**

Remove `yi-agent-rs/crates/yi-agent/src/tui/runtime_prefs.rs` and delete `pub mod runtime_prefs;` from `yi-agent-rs/crates/yi-agent/src/tui/mod.rs`.

- [ ] **Step 2: Remove `RuntimeStartupChoice` and `RuntimeStartupIntent` from `tui/subagents.rs`**

In `yi-agent-rs/crates/yi-agent/src/tui/subagents.rs`, remove the `RuntimeStartupChoice` and `RuntimeStartupIntent` enums (lines 8–26). Keep `root_binding`, `RUNTIME_RESTART_NOTICE`, `runtime_restart_notice_text`, `runtime_restart_notice`, `orphaned_reclaim_notice`, and attached-root helpers intact.

- [ ] **Step 3: Remove `SlashCommand::Runtime`, `RuntimeAction`, `parse_runtime_args`, and `TuiConfigSnapshot` runtime preference fields in `tui/slash.rs`**

In `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`:
1. Remove `use crate::tui::runtime_prefs::RuntimePreference;`.
2. Remove `Runtime` variant from `enum SlashCommand` and its arms in `is_local_only` / `name` / `description` / `argument_usage` / `all`.
3. Remove `pub runtime_preference: String` and `pub runtime_preference_path: std::path::PathBuf` from `TuiConfigSnapshot`, and remove the `  subagent runtime: {}（{}）` line from `TuiConfigSnapshot::render`.
4. Remove `pub enum RuntimeAction` and `pub fn parse_runtime_args`.
5. Remove tests `runtime_command_is_registered_with_usage`, `parse_runtime_args_accepts_status_and_every_state`, `parse_runtime_args_rejects_unknown_input`.
6. Update `TuiConfigSnapshot` literals in `tui/slash.rs` tests to drop the two removed fields.
7. Add tests verifying `/runtime` is no longer registered and `/config` omits `subagent runtime`:

```rust
#[test]
fn runtime_command_is_not_registered() {
    assert_eq!(SlashCommand::from_name("runtime"), None);
    assert!(SlashCommand::all().iter().all(|c| c.name() != "runtime"));
}

#[test]
fn config_render_omits_subagent_runtime_preference() {
    let rendered = sample_config_snapshot().render("test-model", None);
    assert!(!rendered.contains("subagent runtime"));
}
```

(Reuse the existing snapshot builder helper in `tui/slash.rs::tests`, or construct `TuiConfigSnapshot` directly matching the neighboring `/config` test.)

- [ ] **Step 4: Note compilation dependency**

`tui/app.rs` and `main.rs` still reference the removed symbols until Tasks 2 and 3 complete. Do not commit broken intermediate code unless combined, OR finish Tasks 1–3 before running `cargo test` and committing per logical unit; if committing per task, keep Task 1 + Task 2 + Task 3 in one clean buildable commit, or proceed directly to Task 2 and Task 3 before running `cargo test`.

---

### Task 2: Remove startup prompt, `runtime_intent`, `runtime_choice_tx`, and `/runtime` handler from `tui/app.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes: updated `SlashCommand` and `TuiConfigSnapshot` from Task 1.
- Produces:
  - `run_tui(...)` without `runtime_intent` or `runtime_choice_tx` parameters.
  - `run_loop(...)` and `run_loop_with_side(...)` without `runtime_intent` or `runtime_choice_tx` parameters.
  - `LoopBookkeeping::new(process_manager, notifier)` without `runtime_intent` or `runtime_notice_pending`.
  - `InterceptContext` without `runtime_choice_tx`.

- [ ] **Step 1: Remove `runtime_intent` and `runtime_choice_tx` from `run_tui`, `run_loop`, `run_loop_with_side`, `LoopBookkeeping`, and `InterceptContext`**

In `yi-agent-rs/crates/yi-agent/src/tui/app.rs`:
1. Remove `runtime_intent` and `runtime_choice_tx` parameters from `pub fn run_tui` (around lines 207–209, 281–282).
2. Delete `fn runtime_prompt_lines()` (lines 656–665) and `fn persist_runtime_choice(...)` (lines 667–682).
3. Remove `runtime_intent` and `runtime_notice_pending` fields from `struct LoopBookkeeping` and `LoopBookkeeping::new` (lines 1348–1389).
4. Remove `runtime_intent` and `runtime_choice_tx` parameters from `run_loop` and `run_loop_with_side` (lines 1407–1465) and update `LoopBookkeeping::new(&process_manager, notifier)` at line 1511.
5. Delete the `if loop_bk.runtime_notice_pending { ... }` block (lines 1743–1755).
6. Delete the `if let Some(crate::tui::subagents::RuntimeStartupIntent::Prompt) = &loop_bk.runtime_intent { ... }` render block (lines 1830–1854). Keep the `if let Some(text) = &popup_stack.runtime_notice_popup` block immediately below it untouched.
7. Remove `runtime_choice_tx` from `InterceptContext` construction (line 1997), struct definition (lines 3333–3334), and `handle_key_intercepts` destructuring (line 3439).
8. Delete the `if let Some(crate::tui::subagents::RuntimeStartupIntent::Prompt) = &loop_bk.runtime_intent { ... }` key handling block in `handle_key_intercepts` (lines 3613–3654). Keep `popup_stack.runtime_notice_popup = None;` right above it untouched.
9. Delete the `SlashCommand::Runtime => { ... }` match arm (lines 5549–5581).

- [ ] **Step 2: Update all `run_loop` / `run_loop_with_side` / `InterceptContext` / `TuiConfigSnapshot` call sites in `tui/app.rs` tests**

1. Remove the `runtime_intent` and `runtime_choice_tx` arguments from every `run_loop(...)` / `run_loop_with_side(...)` call in `tui/app.rs` tests, and remove `runtime_preference` / `runtime_preference_path` from any `TuiConfigSnapshot` literals in `tui/app.rs`.
2. Delete the obsolete tests that specifically exercised the removed startup prompt, `DisabledNotice`, `AutoStart` pre-seed, `runtime_prompt_lines`, and `/runtime` slash command (around lines 10090–10570, 15165–15295, and 16875–16895). Keep tests covering `SubagentRuntimeUnavailable` / `runtime_notice_popup` / `runtime_restart_notice_text` (e.g., line 10155 if it tests the unavailable popup — split out the prompt part and keep the `SubagentRuntimeUnavailable` popup test!).
3. Add a focused test verifying that on first launch (even when `<workdir>/.yi-agent/preferences.json` contains `{"subagent_runtime":"never"}`), the TUI renders no startup modal, typing `y` enters normal input directly, and `preferences.json` is left untouched:

```rust
#[test]
fn launch_has_no_runtime_prompt_and_ignores_legacy_preferences_file() {
    let project = tempfile::TempDir::new().unwrap();
    let prefs_dir = project.path().join(".yi-agent");
    std::fs::create_dir_all(&prefs_dir).unwrap();
    let prefs_path = prefs_dir.join("preferences.json");
    let legacy = r#"{"subagent_runtime":"never","superpowers_board":true}"#;
    std::fs::write(&prefs_path, legacy).unwrap();

    // Feed 'y', Enter, then Ctrl+Q into run_loop against project.path()
    // Assert:
    // 1. Rendered buffer never contained "启动本地 Agent Runtime?"
    // 2. input_rx received "y" (key went straight to input, not swallowed by a modal)
    // 3. prefs_path content is still byte-for-byte equal to `legacy`
}
```

(Implement using the exact `TestBackend` + `ScriptedEvents` harness already used by neighboring tests in `tui/app.rs`.)

---

### Task 3: Attach TUI subagent runtime unconditionally in `main.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes: `crate::tui::app::run_tui` (new signature from Task 2), `crate::tui::slash::TuiConfigSnapshot` (new shape from Task 1).
- Produces: TUI driver task that attaches the local subagent runtime unconditionally on startup before entering its main `tokio::select!` loop.

- [ ] **Step 1: Remove `startup_intent_for` and `runtime_choice` channel wiring in `main.rs`**

In `yi-agent-rs/crates/yi-agent/src/main.rs`:
1. Delete `fn startup_intent_for(...)` (lines 1674–1694).
2. Remove `let (runtime_choice_tx, mut runtime_choice_rx) = ...`, `let runtime_intent = startup_intent_for(&workdir);`, and the `AutoStart` `try_send` block (lines 3578–3601).
3. Remove `RuntimeChoice(...)` variant from `enum DriverInput` (line 3606).
4. Remove `let runtime_preference = ...` and the `runtime_preference` / `runtime_preference_path` fields from `TuiConfigSnapshot` construction (lines 3647–3663).
5. Remove `runtime_intent` and `Some(runtime_choice_tx)` arguments from the `crate::tui::app::run_tui(...)` call (lines 5017–5020).

- [ ] **Step 2: Run `attach_tui_runtime` directly once before the driver `loop`**

In `yi-agent-rs/crates/yi-agent/src/main.rs`:
1. Move the entire `Some(RuntimeStartupChoice::Start) => { ... }` attach block (lines 4276–4511) to execute unconditionally right after `publish_side_source(...)` (line 3908) and before `loop {` (line 3910).
2. In the `tokio::select!` inside `loop` (lines 3912–3917), remove the `choice = runtime_choice_rx.recv() => DriverInput::RuntimeChoice(choice),` arm, leaving `control_rx.recv()` and `input_rx.recv()`.
3. Delete the `if let DriverInput::RuntimeChoice(choice) = input { ... }` block (lines 4274–4519).
4. Ensure `DriverInput::Control(None)` breaks out of `loop` cleanly just like `DriverInput::Prompt(None)` (check lines 3920–4272: if `Control(None)` currently falls through to `let DriverInput::Prompt(Some(text)) = input else { break; };`, it already breaks; verify there is no dead match warning).

- [ ] **Step 3: Update `main.rs` unit tests**

1. Delete the `startup_intent_for` unit tests (around lines 7960–8020).
2. Update `session_spawn_always_available_disabled_delegation_installs_no_tools` (lines 8581–8591): keep the `if subagents {` assertion for headless `run`, and replace the `RuntimePreference::Never => RuntimeStartupIntent::DisabledNotice` assertion with an assertion confirming TUI no longer gates on `startup_intent_for` / `RuntimePreference`:

```rust
#[test]
fn session_spawn_always_available_disabled_delegation_installs_no_tools() {
    let source = include_str!("main.rs");
    assert!(
        source.contains("if subagents {"),
        "headless must still gate the whole runtime on `--subagents`"
    );
    assert!(
        !source.contains("RuntimePreference::Never"),
        "TUI subagent runtime is always on and must not gate on RuntimePreference"
    );
}
```

- [ ] **Step 4: Run `yi-agent` unit tests**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent
```
Expected: all unit tests compile and pass (0 failed).

- [ ] **Step 5: Commit Tasks 1–3**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/src/
git commit -m "feat(tui): always enable subagent runtime without startup preference"
```

---

### Task 4: Update integration tests and add legacy-preference regression coverage

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs:178-186`
- Modify: `yi-agent-rs/crates/yi-agent/tests/frontend_runtime_lease.rs:553-563`

**Interfaces:**
- Consumes: built `yi-agent` binary with always-on TUI subagent runtime from Task 3.

- [ ] **Step 1: Remove `{"subagent_runtime":"always"}` pre-seeding from `managed_production_integration.rs`**

In `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs` around lines 178–186, remove the comment and `std::fs::write(workdir.join(".yi-agent/preferences.json"), br#"{"subagent_runtime":"always"}"#)` block so the test launches the TUI against a clean `workdir` with no `preferences.json`.

- [ ] **Step 2: Remove `{"subagent_runtime":"always"}` pre-seeding in `frontend_runtime_lease.rs` and verify legacy `"never"` does not block attach**

In `yi-agent-rs/crates/yi-agent/tests/frontend_runtime_lease.rs`:
1. In `a_tui_exit_releases_its_lease` (lines 553–563), remove the `std::fs::create_dir_all` + `std::fs::write(..., br#"{"subagent_runtime":"always"}"#)` block. Now the test also proves a brand-new project with no `preferences.json` attaches the runtime immediately without blocking on a modal.
2. Add a companion test `a_tui_ignores_legacy_never_preference_and_attaches_runtime` that writes `{"subagent_runtime":"never","superpowers_board":true}` to `fixture.workdir.join(".yi-agent/preferences.json")`, spawns the PTY TUI, awaits `terminal.await_runtime_attached(&fixture)`, quits, and asserts `preferences.json` content is unchanged.

- [ ] **Step 3: Run both integration test suites**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent --test frontend_runtime_lease --test managed_production_integration
```
Expected: PASS.

- [ ] **Step 4: Commit integration test updates**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent/tests/frontend_runtime_lease.rs yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs
git commit -m "test(tui): verify TUI attaches subagent runtime without preferences.json"
```

---

### Task 5: Update documentation and run full CI verification

**Files:**
- Modify: `docs/guide.md`
- Modify: `docs/project-management/yi-agent-tui.md`

- [ ] **Step 1: Update `docs/guide.md`**

In `docs/guide.md`:
1. Remove `/runtime` from the `/` command menu table (line 83).
2. Replace line 161 (`` `/runtime always` / `/runtime never` / `/runtime ask` 决定是否自动启动本地运行时。 ``) with a concise note stating that the TUI enables the local subagent runtime automatically on launch (and degrades gracefully if bring-up fails).

- [ ] **Step 2: Update `docs/project-management/yi-agent-tui.md`**

In `docs/project-management/yi-agent-tui.md`:
1. Update the slash command count and list on line 67: remove `/runtime` and the note about `tui/runtime_prefs.rs`.
2. Add a completed (`[x]`) bullet recording that the TUI local subagent runtime is enabled by default without startup modal or preference configuration, with verifiable code locations (`crates/yi-agent/src/main.rs`, `crates/yi-agent/src/tui/app.rs`, `crates/yi-agent/src/tui/slash.rs`) and test commands.
3. Update the completed/total count in `docs/project-management/README.md` if a new bullet is added to `yi-agent-tui.md`.

- [ ] **Step 3: Commit docs**

```bash
git add docs/guide.md docs/project-management/yi-agent-tui.md docs/project-management/README.md
git commit -m "docs(tui): document always-on subagent runtime and removal of /runtime"
```

- [ ] **Step 4: Run full verification gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` exits 0 with all checks green.
