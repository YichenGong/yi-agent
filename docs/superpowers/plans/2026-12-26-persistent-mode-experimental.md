# Experimental Persistent Mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the dev-only experimental `persistent_mode` feature (rolling time budget, incremental prompt injection, `sleep` tool with interjection wake-up, `max_turns` exemption, and root-session isolation) across `yi-agent-flags`, `yi-agent-core`, `yi-agent-tools`, `yi-agent-app-server`, Desktop GUI, and TUI.

**Architecture:** Place the session-scoped `PersistentModeController` state machine inside `yi-agent-core` so both App-Server (Desktop) and local TUI share identical injection, rolling deadline, compaction recovery, and `max_turns` exemption semantics. Inject instructions and deadline updates incrementally into the message stream (never mutating `system_prompt`) to preserve KV prompt cache; keep `ThreadStatus` unchanged and broadcast `Sleeping` via dedicated events; use a `tokio::sync::watch<u64>` counter for race-free interjection wake-up of `SleepTool`.

**Tech Stack:** Rust (`tokio`, `serde`, `ts-rs`, `chrono`, `async-trait`, `cargo nextest`), TypeScript / React (`desktop/`), `just` CI targets.

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-26-persistent-mode-experimental-design.md`.
- Feature flag name: `persistent_mode`, `default: false`, `owner: "yichen"`, `expires_on: "2027-06-30"`, dev-only (`yi-agent-flags` enforces non-dev builds always resolve `false`).
- Session-scoped only: `/persistent` toggles in-memory state on the current root session only. Never write global preferences, never persist to `ThreadStore`, never inherit across new sessions, forks, subagents, or side conversations.
- Never modify `DEFAULT_SYSTEM_PROMPT` or `system_prompt` for persistent mode (incremental message injection only).
- Never modify the `ThreadStatus` enum (`Idle | Running | AwaitingApproval`).
- Default budget: `86_400`s (24h), default refresh interval: `43_200`s (12h, `0` disables renewal). Env overrides: `YI_AGENT_PERSISTENT_BUDGET_SECONDS`, `YI_AGENT_PERSISTENT_REFRESH_SECONDS`.
- `sleep` tool bounds: `seconds` integer in `1..=3600`, optional `reason` string.
- Commit messages use conventional commits (<= 72 chars first line), no `Co-Authored-By` trailers.
- Before final completion: `cargo fmt --all` and `just ci` (from `yi-agent-rs/`) must pass completely, including `just bindings-check`, and `docs/project-management/` must be updated in the same PR/branch.

---

## File Map

| Layer | Create | Modify |
|---|---|---|
| Flags | — | `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` |
| Core | `yi-agent-rs/crates/yi-agent-core/src/persistent_mode.rs` | `yi-agent-rs/crates/yi-agent-core/src/lib.rs`, `tool.rs`, `agent.rs` |
| Tools | `yi-agent-rs/crates/yi-agent-tools/src/sleep.rs` | `yi-agent-rs/crates/yi-agent-tools/src/lib.rs` |
| App-Server | `yi-agent-rs/crates/yi-agent-app-server/src/persistent_gate.rs` | `lib.rs`, `protocol.rs`, `translate.rs`, `session.rs`, `server.rs`, `server/assembly.rs`, `server/transport/scoped.rs`, `server/transport/mod.rs`, `server/driver/turn_driver.rs`, `rpc/mod.rs`, `rpc/thread/settings/mod.rs`, `rpc/thread/settings/model.rs`, `desktop/src/lib/generated/*`, `desktop/src/lib/protocol.ts` |
| Desktop | — | `desktop/src/hooks/useHandshakeRecovery.ts`, `desktop/src/App.tsx`, `desktop/src/lib/slash.ts`, `desktop/src/hooks/useComposerActions.ts`, `desktop/src/lib/threadStore.ts`, `desktop/src/components/StatusBar.tsx`, `desktop/src/components/MainLayout.tsx`, `desktop/src/components/SettingsFlagsTab.tsx`, `desktop/src/lib/i18n/messages/{zh,en}/{common,shell,settings}.ts` |
| TUI | — | `yi-agent-rs/crates/yi-agent/src/main.rs`, `tui/slash.rs`, `tui/app/mod.rs`, `tui/app/state.rs`, `tui/app/slash_exec.rs`, `tui/app/frame.rs`, `tui/statusbar.rs` |

---

### Task 1: Register `persistent_mode` Flag in `yi-agent-flags`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Produces: `pub const yi_agent_flags::registry::PERSISTENT_MODE_FLAG: &str = "persistent_mode";` and its `FlagDef` entry in `REGISTRY`.

- [ ] **Step 1: Write the failing test**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` inside `#[cfg(test)] mod tests`:

```rust
#[test]
fn the_persistent_mode_flag_is_registered() {
    let def = find("persistent_mode").expect("persistent_mode must be in the registry");
    assert!(!def.default, "persistent_mode must default to off");
    assert_eq!(def.name, PERSISTENT_MODE_FLAG);
    assert!(!def.summary.trim().is_empty());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
`cargo nextest run --all-features -p yi-agent-flags -E 'test(the_persistent_mode_flag_is_registered)'`
Expected: FAIL (compile error: `PERSISTENT_MODE_FLAG` not found).

- [ ] **Step 3: Register `PERSISTENT_MODE_FLAG` in `REGISTRY`**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`:

```rust
/// 长跑持久模式（`/persistent`）的总开关。dev-only，默认关闭。
pub const PERSISTENT_MODE_FLAG: &str = "persistent_mode";
```

Add to `REGISTRY`:

```rust
    FlagDef {
        name: PERSISTENT_MODE_FLAG,
        summary: "长跑持久模式：允许在主会话中通过 /persistent 临时开启滚动时间预算与 sleep 工具",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: Run crate tests to verify all registry invariants pass**

Run (from `yi-agent-rs/`): `just test-crate yi-agent-flags`
Expected: PASS (including `every_flag_defaults_to_off`, `no_flag_is_past_its_expiry_date`, `the_persistent_mode_flag_is_registered`).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): register persistent_mode experimental flag"
```

---

### Task 2: Implement `PersistentModeController` in `yi-agent-core`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/persistent_mode.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub const DEFAULT_PERSISTENT_BUDGET_SECONDS: u64 = 86_400;`
  - `pub const DEFAULT_PERSISTENT_REFRESH_SECONDS: u64 = 43_200;`
  - `pub const SLEEP_TOOL_NAME: &str = "sleep";`
  - `pub trait PersistentClock: Send + Sync { fn now_unix_secs(&self) -> i64; }`
  - `pub struct PersistentBudgetConfig { pub budget_seconds: u64, pub refresh_interval_seconds: u64 }` with `Default` and `from_env() -> Self`
  - `pub enum PersistentInjection { Full { content: String, deadline_utc: String }, NewTurnDeadline { content: String, deadline_utc: String }, RenewedDeadline { content: String, deadline_utc: String }, Retire { content: String } }` with `pub fn content(&self) -> &str`
  - `pub struct PersistentModeController` (`Clone`, thread-safe):
    - `new(budget: PersistentBudgetConfig) -> Self`
    - `new_with_clock(budget: PersistentBudgetConfig, clock: Arc<dyn PersistentClock>) -> Self`
    - `is_enabled(&self) -> bool`
    - `set_enabled(&self, enabled: bool) -> bool` (returns `true` if state changed)
    - `on_turn_start(&self)`
    - `on_compaction(&self)`
    - `next_injection(&self) -> Option<PersistentInjection>`
    - `sleep_wake_sender(&self) -> tokio::sync::watch::Sender<u64>` / `notify_sleep_wake(&self)` / `subscribe_sleep_wake(&self) -> tokio::sync::watch::Receiver<u64>`

- [ ] **Step 1: Create `persistent_mode.rs` with unit tests first**

Create `yi-agent-rs/crates/yi-agent-core/src/persistent_mode.rs` defining the types, state machine, UTC formatting (`chrono::DateTime::from_timestamp(secs, 0)` formatted `"%Y-%m-%d %H:%M:%S UTC"`), prompt templates, `watch::channel(0u64)` wake-up helper, and comprehensive unit tests:
- `disabled_controller_emits_nothing`
- `enable_emits_full_once_and_deduplicates_within_turn`
- `rolling_renewal_triggers_at_interval_and_collapses_long_sleep`
- `zero_refresh_interval_keeps_fixed_deadline`
- `new_turn_emits_new_turn_deadline_without_repeating_full_instructions`
- `disable_emits_retire_once_then_silence`
- `compaction_reinjects_full_instructions_with_renewed_deadline`
- `sleep_wake_watch_ignores_stale_notifications`
- `budget_config_parses_env_overrides` (unit-tested via pure parser helper `PersistentBudgetConfig::from_env_values(budget: Option<&str>, refresh: Option<&str>)` to avoid mutating process env in parallel tests)

Export `pub mod persistent_mode;` and re-export key types in `yi-agent-rs/crates/yi-agent-core/src/lib.rs`.

- [ ] **Step 2: Run tests and verify pass**

Run (from `yi-agent-rs/`):
`cargo nextest run --all-features -p yi-agent-core -E 'test(persistent_mode)'`
Expected: PASS on all 9 unit tests.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/persistent_mode.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add PersistentModeController with rolling deadline and wake signal"
```

---

### Task 3: Integrate `PersistentModeController`, Sleep Events, Tool Filtering, and `max_turns` Exemption into `Agent`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/tool.rs` (`ToolEvent`)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs` (`AgentConfig`, `AgentEvent`, `start_run_inner`, `run_loop`, `think_phase`, `act_phase`)

**Interfaces:**
- Consumes: `PersistentModeController`, `PersistentInjection`, `SLEEP_TOOL_NAME` from Task 2.
- Produces:
  - `ToolEvent::SleepStarted { seconds: u64, reason: Option<String> }`
  - `ToolEvent::SleepEnded { elapsed_seconds: u64, reason: Option<String>, woken_by_user: bool }`
  - `AgentEvent::SleepStarted { call_id: String, seconds: u64, reason: Option<String> }`
  - `AgentEvent::SleepEnded { call_id: String, elapsed_seconds: u64, reason: Option<String>, woken_by_user: bool }`
  - `AgentConfig.persistent_mode: Option<PersistentModeController>` (default `None`)
  - `AgentConfig.persistent_mode_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>` (default `None`; when present and returns `false` while `persistent_mode.is_enabled()`, `run_loop` auto-disables the controller before `think_phase` and emits `AgentEvent::PersistentModeChanged { enabled: false }`)
  - `AgentEvent::PersistentModeChanged { enabled: bool }`

- [ ] **Step 1: Write failing integration tests in `yi-agent-core`**

Add mock-provider tests in `yi-agent-core` covering:
1. `persistent_mode_exempts_max_turns`: configure `max_turns = 2`, enable `PersistentModeController`, mock provider returns 3 consecutive tool calls then final answer → completes with `Done(EndTurn)`; when disabled, stops at `max_turns`.
2. `sleep_tool_schema_only_exposed_when_persistent_enabled`: register a mock tool named `"sleep"`, verify `ProviderRequest.tools` excludes `"sleep"` when disabled and includes `"sleep"` when enabled.
3. `persistent_mode_injects_full_and_retire_messages_without_touching_system_prompt`: assert `ProviderRequest.system` is unchanged across enable/renew/disable while messages receive `<persistent_mode>` and `<persistent_mode_update>`.
4. `persistent_mode_gate_shutdown_auto_retires`: flip gate from `true` to `false` mid-run, assert `controller.is_enabled()` becomes `false`, `AgentEvent::PersistentModeChanged { enabled: false }` is emitted, and `Retire` message is injected.
5. `side_agent_config_clears_persistent_mode`: verify `side_agent_config(&parent)` always sets `persistent_mode = None` and `persistent_mode_gate = None`.

- [ ] **Step 2: Run new tests to confirm they fail**

Run (from `yi-agent-rs/`):
`cargo nextest run --all-features -p yi-agent-core -E 'test(persistent_mode_exempts_max_turns) | test(sleep_tool_schema_only_exposed) | test(persistent_mode_injects_full) | test(persistent_mode_gate_shutdown) | test(side_agent_config_clears_persistent_mode)'`
Expected: FAIL (compile error / missing fields).

- [ ] **Step 3: Implement `ToolEvent`, `AgentEvent`, `AgentConfig`, and `run_loop` integration**

1. In `tool.rs`: add `ToolEvent::SleepStarted` and `ToolEvent::SleepEnded`.
2. In `agent.rs`:
   - Add `AgentConfig.persistent_mode: Option<PersistentModeController>` and `AgentConfig.persistent_mode_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>` (default `None` in `Default`).
   - Add `AgentEvent::SleepStarted`, `AgentEvent::SleepEnded`, `AgentEvent::PersistentModeChanged`.
   - In `start_run_inner`: call `controller.on_turn_start()`.
   - In `run_loop`:
     - Before `max_turns` check: if `persistent_mode_gate` returns `false` while `controller.is_enabled()`, call `controller.set_enabled(false)` and emit `AgentEvent::PersistentModeChanged { enabled: false }`.
     - At `max_turns` check: skip limit when `controller.is_enabled()`.
     - After `maybe_auto_compact` succeeds: call `controller.on_compaction()`.
     - Before `think_phase` (after `inject_pending`): if `controller.next_injection()` returns `Some(inj)`, append `Message::user(inj.content())` to `messages` and `session`.
   - In `think_phase`: filter `ctx.tools.schemas()` to exclude `SLEEP_TOOL_NAME` unless `persistent_mode.as_ref().is_some_and(|c| c.is_enabled())`.
   - In `act_phase`: forward `ToolEvent::SleepStarted` → `AgentEvent::SleepStarted` and `ToolEvent::SleepEnded` → `AgentEvent::SleepEnded`.
3. In `side_context.rs`: in `side_agent_config`, explicitly set `persistent_mode = None` and `persistent_mode_gate = None`.

- [ ] **Step 4: Run `yi-agent-core` tests**

Run (from `yi-agent-rs/`): `just test-crate yi-agent-core`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/tool.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/side_context.rs
git commit -m "feat(core): integrate persistent mode lifecycle, sleep events, and max_turns exemption"
```

---

### Task 4: Implement `SleepTool` in `yi-agent-tools`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-tools/src/sleep.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`

**Interfaces:**
- Consumes: `PersistentModeController`, `SLEEP_TOOL_NAME`, `Tool`, `ToolEvent`, `ToolMetadata`, `ToolResult` from `yi-agent-core`.
- Produces:
  - `pub struct SleepTool` (`SleepTool::new(controller: PersistentModeController) -> Self`)
  - `pub fn register_sleep_tool(registry: &mut ToolRegistry, controller: PersistentModeController)`

- [ ] **Step 1: Write `sleep.rs` with failing unit tests**

Create `yi-agent-rs/crates/yi-agent-tools/src/sleep.rs`:
- Constants: `MIN_SLEEP_SECONDS: u64 = 1`, `MAX_SLEEP_SECONDS: u64 = 3600`.
- `SleepTool` holds `controller: PersistentModeController` and an optional injectable sleep duration scaling/sleeper for fast deterministic tests (default `tokio::time::sleep`).
- Implements `Tool`:
  - `name()` → `SLEEP_TOOL_NAME` (`"sleep"`)
  - `metadata()` → `ToolMetadata { read_only: true, requires_confirmation: false, ..Default::default() }`
  - `call_stream(args, tx)`:
    1. Reject if `!self.controller.is_enabled()` with `ToolResult::error("sleep tool is only available when persistent mode is enabled")`.
    2. Parse `seconds: u64` (must be `1..=3600`) and optional `reason: Option<String>` (trimmed, empty → `None`).
    3. Subscribe `let mut wake_rx = self.controller.subscribe_sleep_wake();` and call `wake_rx.borrow_and_update();` BEFORE emitting `SleepStarted` and awaiting (eliminates stale wake race).
    4. Emit `ToolEvent::SleepStarted { seconds, reason: reason.clone() }`.
    5. `tokio::select!` between timer completion and `wake_rx.changed()`.
    6. Compute `elapsed_seconds` and `woken_by_user`.
    7. Emit `ToolEvent::SleepEnded { elapsed_seconds, reason, woken_by_user }`.
    8. Return clear text `ToolResult::text(...)` stating elapsed seconds and whether completed or woken by user interjection.
- Tests in `sleep.rs`:
  - `rejects_when_persistent_mode_disabled`
  - `validates_seconds_bounds` (`0`, `-1`, `3601`, missing)
  - `completes_and_emits_sleep_events`
  - `wakes_early_on_interjection_signal`
  - `ignores_stale_wake_signal_before_sleep_starts`
  - `dropping_future_cancels_cleanly`

Export `pub mod sleep;` and `pub fn register_sleep_tool` in `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`.

- [ ] **Step 2: Run `yi-agent-tools` tests**

Run (from `yi-agent-rs/`):
`cargo nextest run --all-features -p yi-agent-tools -E 'test(sleep)'`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/sleep.rs yi-agent-rs/crates/yi-agent-tools/src/lib.rs
git commit -m "feat(tools): add cancellable sleep tool with interjection wake-up"
```

---

### Task 5: Wire `persistent_gate`, RPC, Notifications, Driver Wake-Up, and TS Bindings in `yi-agent-app-server`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/persistent_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/model.rs`
- Regenerate: `desktop/src/lib/generated/*` and update `desktop/src/lib/protocol.ts`

**Interfaces:**
- Consumes: `PERSISTENT_MODE_FLAG`, `PersistentModeController`, `PersistentBudgetConfig`, `register_sleep_tool`, `AgentEvent::{SleepStarted, SleepEnded, PersistentModeChanged}`.
- Produces:
  - `PersistentGate` closure (`persistent_gate.rs`)
  - `initialize` capability `"persistent_mode": bool`
  - RPC `thread/setPersistentMode` (`{ threadId, enabled } -> { enabled }`, `-32601` when gate off)
  - Notifications (exported via `ts-rs`):
    - `thread/persistentModeChanged { threadId, enabled }`
    - `turn/sleepStarted { threadId, turnId, seconds, reason? }`
    - `turn/sleepEnded { threadId, turnId, elapsedSeconds, wokenByUser }`
  - `ThreadSession.persistent_mode: PersistentModeController`

- [ ] **Step 1: Create `persistent_gate.rs` with unit tests**

Mirror `peer_gate.rs` for `PERSISTENT_MODE_FLAG` (`resolve_from_store`, `from_process_environment`, `constant`, `is_persistent_mode_enabled`), including `gate_closure_reflects_live_flips`, `missing_gate_fails_closed`, and `the_flag_name_matches_the_registry`. Register `pub mod persistent_gate;` in `lib.rs`.

- [ ] **Step 2: Add protocol notifications and `translate.rs` mappings**

In `protocol.rs`:
- Add `Notification::ThreadPersistentModeChanged`, `Notification::TurnSleepStarted`, `Notification::TurnSleepEnded` with `#[serde(rename_all = "camelCase")]` and `#[ts(type = "number")]` on `u64` fields, `#[ts(optional)]` on `Option<String>`.
- Do NOT modify `ThreadStatus`.

In `translate.rs`:
- Map `AgentEvent::SleepStarted` → `Notification::TurnSleepStarted`
- Map `AgentEvent::SleepEnded` → `Notification::TurnSleepEnded`
- Map `AgentEvent::PersistentModeChanged` → `Notification::ThreadPersistentModeChanged`

- [ ] **Step 3: Wire gate, controller, `SleepTool`, RPC, and interjection wake-up**

1. Inject `persistent_gate: PersistentGate` through `scoped.rs` → `RuntimeAttachments` (`server.rs`) → `transport/mod.rs` (`capabilities.persistent_mode` + `AppState.persistent_gate`).
2. When assembling a root `ThreadSession` (`server/assembly.rs` + `session.rs`):
   - Create `PersistentModeController::new(PersistentBudgetConfig::from_env())` (starts disabled).
   - Attach it (and `persistent_gate.clone()`) to root `AgentConfig`; register `SleepTool` via `register_sleep_tool(&mut registry, controller.clone())`.
   - Do NOT attach to subagent workers or side conversations.
   - Store `persistent_mode: PersistentModeController` on `ThreadSession`.
3. In `turn_driver.rs`:
   - Preserve `persistent_mode` and `persistent_mode_gate` when rebuilding `Agent` (e.g., on MCP reload).
   - In the `interject_rx` branch: right after `inbox.interject(...)` succeeds, call `persistent_mode.notify_sleep_wake()`.
4. In `rpc/thread/settings/mod.rs` & `model.rs`:
   - Register `"thread/setPersistentMode"` in `owns()`.
   - Implement handler: require `Scope::Control`, check `persistent_gate::is_persistent_mode_enabled(state.persistent_gate.as_ref())` (return `-32601` if false), parse `threadId` and `enabled: bool`, call `session.persistent_mode.set_enabled(enabled)`, broadcast `Notification::ThreadPersistentModeChanged`, return `{ "enabled": enabled }`. Do NOT write to `ThreadStore`.

- [ ] **Step 4: Write app-server integration tests**

Add integration tests in `yi-agent-app-server`:
1. `persistent_mode_rpc_returns_method_not_found_when_gate_disabled`
2. `persistent_mode_end_to_end_sleep_and_interjection_wakeup`: enable via `thread/setPersistentMode`, run turn with mock provider calling `sleep`, observe `turn/sleepStarted`, send `turn/interject`, observe `turn/sleepEnded` with `wokenByUser == true`, turn completes cleanly.
3. `persistent_mode_not_inherited_by_new_thread_or_fork`

- [ ] **Step 5: Regenerate TS bindings and run app-server tests**

Run (from `yi-agent-rs/`):
1. `cargo nextest run --all-features -p yi-agent-app-server export_bindings`
2. Update `desktop/src/lib/protocol.ts` re-exports if needed.
3. `just test-crate yi-agent-app-server`
4. `just bindings-check`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated desktop/src/lib/protocol.ts
git commit -m "feat(app-server): add persistent_mode gate, RPC, sleep notifications, and TS bindings"
```

---

### Task 6: Add Desktop GUI Support (`/persistent`, Flag Sync, StatusBar Badge, i18n)

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/SettingsFlagsTab.tsx`
- Modify: `desktop/src/lib/slash.ts`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/components/StatusBar.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/common.ts` & `en/common.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts` & `en/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts` & `en/settings.ts`

**Interfaces:**
- Consumes: `thread/setPersistentMode`, `thread/persistentModeChanged`, `turn/sleepStarted`, `turn/sleepEnded`, `flags/list` row `"persistent_mode"` from Task 5.
- Produces: Desktop `/persistent` command, live flag sync, `ThreadView.persistentMode` & `ThreadView.sleeping`, `StatusBar` `∞ Persistent` / `∞ Sleeping` badge.

- [ ] **Step 1: Sync `persistent_mode` flag in `useHandshakeRecovery.ts`, `App.tsx`, and `SettingsFlagsTab.tsx`**

1. Add `setPersistentModeFlagEnabled: (enabled: boolean) => void` to `HandshakeRecoveryDeps` and read `read("persistent_mode")` in `flagsP` (fail-closed `false`).
2. In `App.tsx`: add `const [persistentModeFlagEnabled, setPersistentModeFlagEnabled] = useState<boolean | null>(null);`, wire into `createHandshakeRecovery`, and re-read `persistent_mode` in `flagsCall` after `flags/set`.
3. In `SettingsFlagsTab.tsx`: add a concise hint under `row.name === "persistent_mode"` explaining usage (`/persistent` inside a root conversation).

- [ ] **Step 2: Add `/persistent` slash command and i18n keys**

1. Add `zh` and `en` keys in `messages/{zh,en}/{common,shell,settings}.ts` (ensuring `en.ts` satisfies `Record<MessageKey, string>`):
   - `common.slash.persistent`, `common.slash.persistentUsage`
   - `shell`: enabled/disabled notice, flag-off notice, invalid-arg notice, `status.persistent`, `status.sleeping`, `status.sleepingWithReason`
   - `settings.flags.persistentModeHint`
2. In `desktop/src/lib/slash.ts`:
   - Add `persistent` spec (`availableDuringTurn: true`, `needsArg: false`, `usage: "[on|off]"`) and include it in `getHelpGroups()`.
   - Support filtering `persistent` out of completion/help when `persistentModeFlagEnabled !== true` (keep `slash.test.ts` help-group parity test passing).
3. In `desktop/src/hooks/useComposerActions.ts`:
   - Handle `case "persistent"` in `onSlashCommand`:
     - Reject if in side conversation or flag disabled (emit clear notice).
     - Parse `""` (toggle), `"on"`, `"off"`; reject unknown args with usage notice.
     - Call `thread/setPersistentMode` and emit system notice confirming session-only state.

- [ ] **Step 3: Track `persistentMode` & `sleeping` in `threadStore.ts` and render `StatusBar` badge**

1. Extend `ThreadView` in `desktop/src/lib/threadStore.ts`:
   - `persistentMode: boolean` (default `false`)
   - `sleeping: { seconds: number; reason?: string; startedAt: number } | null` (default `null`)
2. Handle notifications in `threadStore.ts`:
   - `thread/persistentModeChanged`: update `v.persistentMode` (if `false`, also clear `v.sleeping`).
   - `turn/sleepStarted`: set `v.sleeping = { seconds, reason, startedAt: Date.now() }`.
   - `turn/sleepEnded`: set `v.sleeping = null`.
   - `turn/completed` / `thread/status/updated` with `"idle"`: clear `v.sleeping = null`.
3. In `StatusBar.tsx` and `MainLayout.tsx`:
   - Add optional `persistentBadge?: { mode: "persistent" | "sleeping"; seconds?: number; reason?: string } | null` prop (modelled on `InferenceBadge`: hidden when `null`).
   - Render `∞ Sleeping` (with tooltip showing target duration + reason) when sleeping, or `∞ Persistent` when persistent mode is enabled on the active root thread.

- [ ] **Step 4: Write/update Desktop unit tests and typecheck**

Update/add tests in `desktop/src/lib/slash.test.ts`, `desktop/src/lib/threadStore.test.ts` (or matching test file), and `StatusBar` tests.
Run (from `desktop/`):
`npm test && npm run typecheck` (or the workspace's exact `package.json` test/typecheck scripts).
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src
git commit -m "feat(desktop): add /persistent command, flag sync, and status bar badge"
```

---

### Task 7: Add TUI Support (`/persistent`, Flag Gate, Wake-Up, StatusBar Segment)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/state.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/slash_exec.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/frame.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs`

**Interfaces:**
- Consumes: `PERSISTENT_MODE_FLAG`, `PersistentModeController`, `PersistentBudgetConfig`, `register_sleep_tool`, `AgentEvent::{SleepStarted, SleepEnded, PersistentModeChanged}`.
- Produces: TUI `/persistent [on|off]` command, interjection wake-up in local TUI driver, `∞ Persistent` / `∞ Sleeping` status bar segment.

- [ ] **Step 1: Wire `PersistentModeController` and `SleepTool` in `main.rs`**

1. Read `let persistent_mode_flag = yi_agent_flags::is_enabled(yi_agent_flags::registry::PERSISTENT_MODE_FLAG);` and pass into `TuiConfigSnapshot.persistent_mode_flag_enabled`.
2. Construct `PersistentModeController::new(PersistentBudgetConfig::from_env())` for the root TUI `Agent`, attach `persistent_mode` and `persistent_mode_gate` (`Arc::new(|| yi_agent_flags::is_enabled(PERSISTENT_MODE_FLAG))`) to `AgentConfig`, and call `register_sleep_tool(&mut registry, controller.clone())`.
3. Pass a clone of `controller` to `TuiApp` (via `AppEnv`) and to the TUI driver loop; when the driver calls `agent.interject(...)` for a queued mid-turn message, immediately call `controller.notify_sleep_wake()`.

- [ ] **Step 2: Add `SlashCommand::Persistent` and `exec_local_slash` handler**

1. In `tui/slash.rs`:
   - Add `SlashCommand::Persistent` (`name: "persistent"`, `argument_usage: Some("[on|off]")`).
   - Add `parse_persistent_args(args: Option<&str>) -> Result<Option<bool>, String>` (`None` → toggle, `Some(true)` → on, `Some(false)` → off).
   - Hide from `CommandPopup` when `persistent_mode_flag_enabled == false` or `PopupScope::Side`.
2. In `tui/app/slash_exec.rs`:
   - Handle `SlashCommand::Persistent`: check live `yi_agent_flags::is_enabled(PERSISTENT_MODE_FLAG)` (reject with clear notice if disabled), toggle/set `self.env.persistent_mode`, update `self.session.persistent_mode`, push separator feedback (`∞ 已开启 Persistent 模式（仅当前会话生效）` / `已关闭 Persistent 模式`).

- [ ] **Step 3: Render `∞ Persistent` / `∞ Sleeping` in `tui/statusbar.rs`**

1. In `tui/app/state.rs` & `tui/app/mod.rs`:
   - Track `persistent_mode: bool` and `sleeping: Option<SleepDisplay>` on `SessionUi`.
   - Handle `AgentEvent::SleepStarted` / `SleepEnded` / `PersistentModeChanged`; clear `sleeping` on turn completion/cancellation.
2. In `tui/statusbar.rs` & `tui/app/frame.rs`:
   - Pass persistent/sleeping indicator into `render_statusbar_with_side_activity`.
   - Insert `∞ Sleeping` or `∞ Persistent` segment using the existing `push(&mut spans, span, &mut used)` width-budget helper right after the active task segment (higher priority than cost/model segments).

- [ ] **Step 4: Write TUI unit tests and run crate tests**

Add tests in `tui/slash.rs` (`parse_persistent_args`, command catalog uniqueness, flag-gated visibility) and `tui/statusbar.rs` (`renders_persistent_and_sleeping_segments_within_budget`).
Run (from `yi-agent-rs/`): `just test-crate yi-agent`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src
git commit -m "feat(tui): add /persistent command, sleep wake-up, and status bar indicator"
```

---

### Task 8: Final Verification, Project Management Docs, and CI Gate

**Files:**
- Modify: `docs/project-management/` (relevant module tracking file + `docs/project-management/README.md` counts)

- [ ] **Step 1: Update `docs/project-management/` tracking**

Record the completed experimental `persistent_mode` deliverables with verifiable criteria (crate paths + test commands) and update counts in `docs/project-management/README.md`.

- [ ] **Step 2: Format and run full CI**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all
just ci
```
Expected: All checks green (`fmt`, `clippy`, `bindings-check`, `msrv-check`, `nextest`, desktop checks).

- [ ] **Step 3: Commit docs update**

```bash
git add docs/project-management
git commit -m "docs(pm): record experimental persistent_mode progress"
```
