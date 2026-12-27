# Windows CLI Runtime Popup Removal & Double-Input Regression Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate the residual startup-style centered `子 Agent runtime` modal popup (`render_runtime_notice_popup`) so degradation is reported only via the existing non-blocking transcript notice, and harden Windows `KeyEventKind::Release` filtering with `side_flow` coverage and end-to-end TUI regression tests preventing `hi` -> `hhii`.

**Architecture:** Remove `runtime_notice_popup` from `PopupStack`, frame rendering, event ingestion, and key routing while keeping `tui/history.rs`'s non-blocking `Separator` line for `AgentEvent::SubagentRuntimeUnavailable`. Add `KeyEventKind::Release` early-return guard to `side_flow::handle_side_key` (complementing `2026-12-27-windows-optimization` Task 5's guards in `tui/app/mod.rs` and `tui/app/input_routing.rs`) and add end-to-end `TuiTestHarness` tests simulating Windows `Press`/`Release` key event pairs.

**Tech Stack:** Rust (`edition = "2024"`), `ratatui`, `crossterm`, `cargo nextest`, `just ci`.

---

### Task 1: Remove the Centered `runtime_notice_popup` Modal and Keep Non-Blocking Transcript Notice

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/frame.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`

- [ ] **Step 1: Write/update failing test asserting `SubagentRuntimeUnavailable` renders no centered modal popup**

In `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`:
1. Update `runtime_failure_alert_does_not_swallow_the_dismissing_key` (around line 3523) or add a sibling test `runtime_unavailable_renders_transcript_notice_without_modal_popup`:
   - Send `AgentEvent::SubagentRuntimeUnavailable { stage: "runtime attach".into(), cause: "pipe busy".into() }` into `TuiTestHarness`.
   - Drive a frame and quit with `Ctrl+Q`.
   - Capture the rendered `TestBackend` buffer text (with whitespace stripped).
   - Assert `!screen.contains("按任意键继续")` (no centered modal popup box).
   - Assert `screen.contains("重启yi-agent后即可用")` and `screen.contains(crate::build_info::VERSION)` (non-blocking transcript separator notice is still visible with the version).

- [ ] **Step 2: Run the test to verify it fails before the change**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(runtime_unavailable_renders_transcript_notice_without_modal_popup)'`
Expected: FAIL because `render_runtime_notice_popup` currently draws the centered modal titled `子 Agent runtime 未启用（按任意键继续）`.

- [ ] **Step 3: Remove `runtime_notice_popup` from popup state, event loop, frame renderer, and key router**

1. `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`:
   - Remove `pub(crate) runtime_notice_popup: Option<String>,` from `PopupStack` and its initialization `runtime_notice_popup: None,` in `PopupStack::new()`.
   - Remove `pub(crate) fn render_runtime_notice_popup(...)` (lines 650-694).
2. `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`:
   - In the `if let AgentEvent::SubagentRuntimeUnavailable { stage, cause } = &event` block (around line 1373), keep the `tracing::warn!` log and remove the `self.popups.runtime_notice_popup = Some(...);` assignment.
3. `yi-agent-rs/crates/yi-agent/src/tui/app/frame.rs`:
   - Remove the `if let Some(text) = &self.popups.runtime_notice_popup { render_runtime_notice_popup(f, text, chunks[0]); }` block (around line 548).
4. `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`:
   - Remove `popup_stack.runtime_notice_popup = None;` and its obsolete comment (around line 418-423).
5. `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`:
   - Remove the two obsolete popup-only layout tests `the_failure_alert_is_rendered_into_the_viewport` and `the_failure_alert_keeps_the_version_on_the_remedys_line` (lines 12070-12155) that called `render_runtime_notice_popup` directly, since `runtime_unavailable_renders_transcript_notice_without_modal_popup` now covers the end-to-end transcript notice + version invariant.
   - Verify `yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs:372` comment (update reference if it mentions `render_runtime_notice_popup` only as doc prose, optional).

- [ ] **Step 4: Run `yi-agent` tests to verify Task 1 passes**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(runtime_unavailable|runtime_failure_alert)'`
Expected: PASS.

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui
git commit -m "fix(tui): remove centered subagent runtime notice modal popup"
```

---

### Task 2: Guard `side_flow::handle_side_key` Against `KeyEventKind::Release` & Add End-to-End Windows Double-Input Regression Tests

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/side_flow.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`

- [ ] **Step 1: Write failing tests for Windows `KeyEventKind::Release` in side_flow and end-to-end TUI harness**

1. In `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`:
   - Add `windows_key_release_events_do_not_duplicate_typed_characters`:
     - Construct `KeyEvent::new_with_kind(code, mods, KeyEventKind::Press)` and `KeyEvent::new_with_kind(code, mods, KeyEventKind::Release)` pairs for `'h'`, `'i'`, and `Enter`, followed by `Ctrl+Q` (`Press`).
     - Run through `TuiTestHarness`.
     - Assert `input_rx.try_recv().unwrap() == "hi"` (and `input_rx.try_recv().is_err()` so `Enter` Release does not submit a second empty turn).
   - Add `windows_ctrl_c_release_does_not_immediately_quit`:
     - Feed `Ctrl+C` (`Press`), `Ctrl+C` (`Release`), `'o'` (`Press`/`Release`), `'k'` (`Press`/`Release`), `Enter` (`Press`/`Release`), `Ctrl+Q` (`Press`).
     - Run through `TuiTestHarness`.
     - Assert `input_rx.try_recv().unwrap() == "ok"` (proving the `Ctrl+C` Release did not trigger a second Ctrl+C quit).
   - Add `side_flow_ignores_key_release_events`:
     - Call `super::side_flow::handle_side_key` directly with `'h'` (`Press`), `'h'` (`Release`), `'i'` (`Press`), `'i'` (`Release`).
     - Assert `side.input.buffer == "hi"`.

- [ ] **Step 2: Run the new tests to verify `side_flow_ignores_key_release_events` fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(windows_key_release|windows_ctrl_c_release|side_flow_ignores_key_release)'`
Expected: `side_flow_ignores_key_release_events` FAILS (`side.input.buffer == "hhii"`). (If `tui/app/mod.rs` does not yet filter `Release`, the other two fail too; verify `tui/app/mod.rs:1576` filters `KeyEventKind::Release` as delivered by `2026-12-27-windows-optimization`.)

- [ ] **Step 3: Guard `handle_side_key` (and verify main loop guard)**

1. In `yi-agent-rs/crates/yi-agent/src/tui/app/side_flow.rs`, at the top of `pub(crate) fn handle_side_key`:
   ```rust
   if key.kind == crossterm::event::KeyEventKind::Release {
       return KeyOutcome::None;
   }
   ```
2. Verify `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs` drops `key.kind == crossterm::event::KeyEventKind::Release` at the top of `Some(Event::Key(key)) =>` (if not already present, add `if key.kind == crossterm::event::KeyEventKind::Release { continue; }`).

- [ ] **Step 4: Run TUI crate tests**

Run: `cd yi-agent-rs && just test-crate yi-agent`
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui
git commit -m "fix(tui): guard side_flow against KeyEventKind::Release and add Windows input regression tests"
```

---

### Task 3: Full Formatting & CI Verification

**Files:**
- Verify workspace formatting and CI checks.

- [ ] **Step 1: Format and run `just ci`**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: All checks green, zero warnings or failures.
