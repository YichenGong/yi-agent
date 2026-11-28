# TUI Subagent Runtime Always-On Design

**Date:** 2026-11-29
**Status:** Approved

## Goal

Remove user-facing configuration of the local subagent runtime in the TUI and enable it unconditionally on TUI launch. First-time and returning TUI launches no longer show the "启动本地 Agent Runtime?" startup prompt, no longer read or write `subagent_runtime` in `<workdir>/.yi-agent/preferences.json`, and no longer expose the `/runtime` slash command or a `subagent runtime` entry in `/config`.

## Scope

### Included

- Remove `tui/runtime_prefs.rs` and its module export in `tui/mod.rs`.
- Remove `RuntimeStartupChoice` and `RuntimeStartupIntent` from `tui/subagents.rs`.
- Remove `startup_intent_for`, `runtime_choice_tx`/`runtime_choice_rx`, and `DriverInput::RuntimeChoice` from `main.rs`.
- In `main.rs`, run the TUI subagent runtime attach directly once inside the TUI driver task before entering its main `tokio::select!` loop.
- Remove the startup prompt dialog, y/n/Esc prompt key handling, `DisabledNotice` banner, `runtime_prompt_lines`, `persist_runtime_choice`, and `SlashCommand::Runtime` handling from `tui/app.rs`.
- Remove `SlashCommand::Runtime`, `RuntimeAction`, `parse_runtime_args`, and the `runtime_preference` / `runtime_preference_path` fields of `TuiConfigSnapshot` from `tui/slash.rs`.
- Update unit tests, integration tests, `docs/guide.md`, and `docs/project-management/yi-agent-tui.md`.

### Preserved (Out of Scope)

- Failure degradation path: if attaching the local subagent runtime fails at launch, the driver still emits `AgentEvent::SubagentRuntimeUnavailable`, and the TUI still shows the dismissible `runtime_notice_popup` and transcript restart notice while keeping the session usable without delegation.
- Headless CLI (`yi-agent run`): retains `--subagents` gating unchanged.
- Shared `<workdir>/.yi-agent/preferences.json`: other keys (such as `superpowers_board`) are untouched; the TUI neither reads nor writes this file for subagent runtime startup.
- Runtime inspection/control commands unrelated to startup preference (`/daemon`, `/agents`, `/agent`, etc.).

## Architecture & Data Flow

1. **Launch:** `main.rs` spawns the async TUI driver task and the blocking TUI render thread (`run_tui`), without constructing `runtime_intent` or `runtime_choice_tx/rx`.
2. **Immediate Attach:** After initializing the `Agent` and publishing the side-conversation source, the driver task directly invokes `attach_tui_runtime(&cli, &config, thread_id)` before entering its main `loop`.
   - On `TuiRuntimeSession::Attached`: binds foreground root / managed channel / `FrontendLeaseHandle`, rebuilds `Agent` with delegation tools, publishes updated side source, and emits `AgentEvent::OrphanedTasksReclaimed` if applicable — identical to the previous `RuntimeStartupChoice::Start` branch.
   - On `TuiRuntimeSession::Unavailable { reason }`: logs a warning and sends `AgentEvent::SubagentRuntimeUnavailable` — identical to the previous failure path.
3. **Non-blocking First Frame:** Because the driver runs on the Tokio runtime while `run_tui` runs on `spawn_blocking`, the TUI renders immediately with no startup dialog. Any user prompt submitted while attach is still completing queues in `input_rx` and is processed once the driver enters the `loop`.
4. **Teardown:** When the TUI exits, `input_tx` and `control_tx` drop, causing the driver `loop` to exit (when `Prompt(None)` or `Control(None)` is observed). Teardown still detaches the root and releases `frontend_lease` on exit.

Note on driver loop exit: previously `RuntimeChoice(None) => break` also caused loop exit when `runtime_choice_tx` dropped. Removing `runtime_choice_rx` leaves `control_rx.recv()` and `input_rx.recv()`. In `main.rs`, `DriverInput::Control(None)` and `DriverInput::Prompt(None)` both break out of the loop, because both `control_tx` and `input_tx` are owned by `run_tui` and dropped when `run_tui` returns.

## Error Handling

- Runtime attach failure never aborts TUI startup; it degrades to no-delegation with the existing `SubagentRuntimeUnavailable` notice.
- Legacy `<workdir>/.yi-agent/preferences.json` files (including ones containing `{"subagent_runtime":"never"}` or malformed JSON) are completely ignored and never rewritten.

## Verification

- Unit tests in `yi-agent`:
  - `SlashCommand::from_name("runtime")` returns `None` and `/runtime` is absent from `SlashCommand::all()`.
  - `/config` output does not contain `subagent runtime`.
  - TUI launches directly into normal input mode without any startup prompt dialog; typing `y`/`n`/`Esc` goes straight to normal TUI handling.
  - Legacy `{"subagent_runtime":"never"}` in `<workdir>/.yi-agent/preferences.json` is neither modified nor prevents startup.
  - Headless `--subagents` gate assertion remains intact.
- Integration tests (`managed_production_integration`, `frontend_runtime_lease`): pass without writing `{"subagent_runtime":"always"}` to `<workdir>/.yi-agent/preferences.json`.
- Full gate: `cargo fmt --all` and `just ci` green in `yi-agent-rs/`.
