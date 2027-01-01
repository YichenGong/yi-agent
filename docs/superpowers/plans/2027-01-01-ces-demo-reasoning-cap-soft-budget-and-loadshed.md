# CES Demo Reasoning Cap, Soft Budget & oellm Load-Shedding Retry Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate CES Demo 3D-game timeouts and late-stage `inference_failed (-4)` crashes by tightening pure-reasoning stream guard to 6,000 events, capping visual QA to 4 rounds, adding runtime soft-budget countdown reminders, and performing progressive deterministic load-shedding on `oellm runtime failed: inference_failed (-4)` retries — all strictly gated on `ces_demo_enabled`.

**Architecture:**
1. Extend `StreamResilienceConfig` / `StreamGuard` (`stream_guard.rs`) with `max_reasoning_events_per_turn = 6_000` and `StreamGuardTrip::MaxReasoningEventsExceeded`; enhance `agent.rs` corrective retry for reasoning trips with a targeted short-reasoning nudge and automatic `reasoning_effort` step-down to `"low"`.
2. Tighten `ces_demo_convergence_section!()` in `system_prompt.rs` to cap visual verification at 4 rounds with explicit stop criteria and prohibit ad-hoc multi-state QA scripts after checks pass.
3. Add `yi-agent-core/src/ces_demo_budget.rs` to generate ephemeral countdown/wrap-up reminders from `(turn, visual_qa_rounds)` and wire it into `TurnState` + `think_phase` in `agent.rs`.
4. Add `yi-agent-core/src/ces_demo_loadshed.rs` to detect `oellm runtime failed` / `inference_failed` server errors and progressively shed request context (Levels 1 -> 2 -> 3) while preserving `ToolUse`/`ToolResult` pairing and never mutating `Session`.

**Tech Stack:** Rust (`yi-agent-core`), `cargo nextest`, `just ci-fast`, `just ci`.

**Design Spec:** [Spec](../specs/2027-01-01-ces-demo-reasoning-cap-soft-budget-and-loadshed-design.md)

---

### Task 1: Pure-Reasoning Stream Guard Cap (`stream_guard.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs`

- [ ] **Step 1: Write failing unit tests in `stream_guard.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs` (`mod tests`):
1. `ces_demo_default_caps_reasoning_events_at_6000_while_keeping_total_16000`: asserts `cfg.max_reasoning_events_per_turn == 6_000` and `cfg.max_events_per_turn == 16_000`.
2. `max_reasoning_events_trips_without_affecting_tool_deltas`: with `max_reasoning_events_per_turn = 5` and `max_events_per_turn = 20`, 10 `tool_delta` events do NOT trip, then 5 `reasoning` events do NOT trip, and the 6th `reasoning` event trips `StreamGuardTrip::MaxReasoningEventsExceeded { reasoning_events: 6, limit: 5 }`.
3. `disabled_guard_never_trips_on_reasoning_events`: disabled config never trips even above `max_reasoning_events_per_turn`.

- [ ] **Step 2: Run tests to verify failure**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(max_reasoning_events|ces_demo_default_caps_reasoning)'
```
Expected: compile failure (`max_reasoning_events_per_turn` / `MaxReasoningEventsExceeded` not defined yet).

- [ ] **Step 3: Implement `max_reasoning_events_per_turn` and `MaxReasoningEventsExceeded`**

In `yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs`:
- Add `pub max_reasoning_events_per_turn: u64` to `StreamResilienceConfig` (default `6_000` in `disabled()`, inherited by `ces_demo_default()`).
- Add `MaxReasoningEventsExceeded { reasoning_events: u64, limit: u64 }` to `StreamGuardTrip`.
- Track `reasoning_events: u64` in `StreamGuard`, increment on `ProviderEvent::ReasoningDelta`, and return `Some(StreamGuardTrip::MaxReasoningEventsExceeded { .. })` when `self.reasoning_events > self.config.max_reasoning_events_per_turn`.
- Fix any struct literal initializers of `StreamResilienceConfig` across `yi-agent-core` tests (use `..StreamResilienceConfig::disabled()` or set `max_reasoning_events_per_turn`).

- [ ] **Step 4: Run stream_guard tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(stream_guard)'
```
Expected: all PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs
git commit -m "feat(core): add 6000-event pure-reasoning stream guard cap for CES Demo"
```

---

### Task 2: Tighten Visual QA Cap to 4 Rounds in `CES_DEMO_SYSTEM_PROMPT` (`system_prompt.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`

- [ ] **Step 1: Update unit test in `system_prompt.rs` to assert the 4-round cap and stop criteria**

Extend `ces_demo_system_prompt_includes_convergence_and_no_dangling_promise_rules` to assert:
- `CES_DEMO_SYSTEM_PROMPT` contains:
  - `"at most 4"` (visual verification rounds cap)
  - `"no glaring visual defects"` (clear stop criterion)
  - `"ad-hoc multi-state screenshot"` (prohibiting endless custom QA screenshot harnesses)
- `DEFAULT_SYSTEM_PROMPT` contains none of those CES-Demo-specific rules.

- [ ] **Step 2: Run test to verify failure**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_system_prompt_includes_convergence)'
```
Expected: FAIL.

- [ ] **Step 3: Update `ces_demo_convergence_section!()` in `system_prompt.rs`**

Update the third bullet under `Visual verification & iteration:` in `ces_demo_convergence_section!()` to state:
- Limit visual verification (`view_image` rounds) to **at most 4 rounds total** for the entire task.
- Once automated checks pass and a fresh screenshot confirms core functionality with no glaring visual defects (blank screen, clipping, broken layout, unreadable text), stop visual tuning and deliver immediately; do not write ad-hoc multi-state screenshot scripts or enter open-ended tuning loops.

- [ ] **Step 4: Run prompt tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(system_prompt)'
```
Expected: all PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs
git commit -m "feat(core): cap CES Demo prompt visual QA to 4 rounds with stop criteria"
```

---

### Task 3: Runtime Soft Budget & Countdown Module (`ces_demo_budget.rs`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/ces_demo_budget.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`

- [ ] **Step 1: Register `pub(crate) mod ces_demo_budget;` in `lib.rs` and write `ces_demo_budget.rs` with unit tests**

Implement constants (`CES_DEMO_MAX_VISUAL_QA_ROUNDS = 4`, `CES_DEMO_TURN_WARN_START = 18`, `CES_DEMO_TURN_WRAP_UP = 22`, `CES_DEMO_TURN_SOFT_TARGET = 25`) and `pub(crate) fn build_soft_budget_reminder(turn: u32, visual_qa_rounds: u32) -> Option<String>`.

Include unit tests covering:
- `(turn = 1, visual_qa_rounds = 0)` -> `None`
- `(turn = 17, visual_qa_rounds = 2)` -> `None`
- `(turn = 5, visual_qa_rounds = 3)` -> `Some` containing `"3/4"` and `"1 round remaining"`
- `(turn = 5, visual_qa_rounds = 4)` -> `Some` containing `"4/4"` and `"Do not capture more screenshots"`
- `(turn = 18, visual_qa_rounds = 1)` -> `Some` containing `"turn 18/25"`
- `(turn = 22, visual_qa_rounds = 1)` -> `Some` containing `"Wrap up immediately"`
- `(turn = 24, visual_qa_rounds = 5)` -> `Some` combining both visual QA exhaustion and turn wrap-up in one concise notice.

- [ ] **Step 2: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_budget)'
```
Expected: all PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/ces_demo_budget.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add CES Demo soft-budget countdown reminder helper"
```

---

### Task 4: Progressive Deterministic Load-Shedding for `inference_failed (-4)` (`ces_demo_loadshed.rs`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/ces_demo_loadshed.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`

- [ ] **Step 1: Register `pub(crate) mod ces_demo_loadshed;` in `lib.rs` and write `ces_demo_loadshed.rs` with unit tests**

Implement:
- `pub(crate) fn is_oellm_inference_failed(error: &ProviderError) -> bool`: matches `ProviderError::Server(msg)` containing `"inference_failed"` or `"oellm runtime failed"` (case-insensitive).
- `pub(crate) struct LoadShedStats { pub level: u8, pub messages_before: usize, pub messages_after: usize, pub bytes_before: usize, pub bytes_after: usize }`.
- `pub(crate) fn shed_messages_for_inference_retry(messages: &[Message], level: u8) -> (Vec<Message>, LoadShedStats)`:
  - Level 1: preserve `messages[0]` and tail 8 messages; truncate old `ToolResult` text (>400 chars, UTF-8 char-boundary safe), replace old `Image` blocks with placeholder text, compact old `ToolUse` inputs (>600 serialized bytes, preserving `"path"` if present).
  - Level 2: preserve `messages[0]` (if `Role::User`) + synthetic bridge notice + tail 6 messages aligned to a non-`Role::Tool` start index (never orphan `Role::Tool`).
  - Level 3+: same as Level 2 with tail 4 messages aligned to a non-`Role::Tool` start index.

Include unit tests covering:
- `is_oellm_inference_failed` positive (`Server("500: oellm runtime failed: inference_failed (-4)")`) and negative (`RateLimited`, `Auth`, `Server("502 bad gateway")`).
- Level 1 truncates large old `ToolResult` (including multi-byte Chinese UTF-8 text) and large old `ToolUse` `write` inputs while keeping initial user prompt and last 8 messages intact.
- Level 2 & Level 3 reduce message count, keep initial user prompt, and never start the kept tail with an orphaned `Role::Tool` message.
- Short message histories (`len <= 6`) do not panic or drop messages.

- [ ] **Step 2: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_loadshed)'
```
Expected: all PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/ces_demo_loadshed.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add deterministic load-shedding helper for oellm inference_failed retries"
```

---

### Task 5: Wire Reasoning Recovery, Soft Budget & Load-Shedding Retry into `agent.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`

- [ ] **Step 1: Add `visual_qa_rounds: u32` to `TurnState` and increment on `view_image` turns**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
- Add `visual_qa_rounds: u32` (initialized to `0`) to `TurnState`.
- In `run_loop`, when `tool_uses` is non-empty and contains any `(_, name, _)` with `name == "view_image"`, increment `state.visual_qa_rounds = state.visual_qa_rounds.saturating_add(1)` once per turn.

- [ ] **Step 2: Wire reasoning recovery nudge + effort step-down, soft-budget ephemeral reminder, and `inference_failed` progressive load-shedding in `think_phase`**

In `think_phase` (`yi-agent-rs/crates/yi-agent-core/src/agent.rs`):
1. Add `REASONING_RECOVERY_NUDGE_TEXT`.
2. Track `let mut lower_reasoning_effort = false;` and `let mut inference_loadshed_level: u8 = 0;`.
3. When building `request_for_attempt` from frozen `req`:
   - Sample `ces_demo_active` from `ctx.effective_config` snapshot.
   - Compute `soft_budget_reminder = if ces_demo_active { crate::ces_demo_budget::build_soft_budget_reminder(turn, state.visual_qa_rounds) } else { None };`.
   - Clone `req` whenever `inference_loadshed_level > 0 || lower_reasoning_effort || ephemeral_suffix.is_some() || soft_budget_reminder.is_some()`.
   - If `inference_loadshed_level > 0`, replace `cloned.messages` with `shed_messages_for_inference_retry(&cloned.messages, inference_loadshed_level).0`.
   - If `lower_reasoning_effort`, step down `cloned.params.reasoning_effort` to `Some("low".to_string())` whenever it is `Some(eff)` and `!eff.eq_ignore_ascii_case("low")`.
   - Merge `soft_budget_reminder` with `ephemeral_suffix` cleanly into at most one trailing `Message::user(...)` (never producing two consecutive `Role::User` messages and never touching `state.messages` or `ctx.session`).
4. In the `GuardTripped` corrective-retry branch:
   - If `StreamEnd::GuardTripped(StreamGuardTrip::MaxReasoningEventsExceeded { .. } | StreamGuardTrip::RepetitionLoop { channel: StreamGuardChannel::Reasoning, .. })`, use `REASONING_RECOVERY_NUDGE_TEXT` and set `lower_reasoning_effort = true`.
5. In both `ConsumeOutcome::Drained` (`StreamEnd::Failed(ref err)`) and `ConsumeOutcome::Rejected(ref error, _)`:
   - If `ces_demo_active` and `crate::ces_demo_loadshed::is_oellm_inference_failed(err)` and `handle_think_retry` returns `RetryDecision::Retry`, increment `inference_loadshed_level = inference_loadshed_level.saturating_add(1)` and emit `tracing::warn!` with shedding stats.

- [ ] **Step 3: Write integration unit tests in `agent.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
1. `reasoning_guard_trip_uses_short_reasoning_nudge_and_steps_down_effort`:
   - Configure `reasoning_effort = Some("high")`, `max_reasoning_events_per_turn = 3`, `ces_demo_mode_gate = Some(|| true)`.
   - Attempt 1 emits 4 `ReasoningDelta` events -> guard trips `MaxReasoningEventsExceeded`.
   - Attempt 2 succeeds -> assert request 2 carried `REASONING_RECOVERY_NUDGE_TEXT` and `params.reasoning_effort == Some("low")`.
2. `ces_demo_soft_budget_injects_ephemeral_reminder_without_polluting_session`:
   - Script 3 turns calling `view_image` (including one turn with 2 parallel `view_image` calls counting as 1 round), then assert turn 4's outbound `ProviderRequest` includes the `3/4` visual QA reminder while `agent.session().messages()` does NOT contain it.
   - Verify with `ces_demo_mode_gate: None` no reminder is injected.
3. `ces_demo_oellm_inference_failed_triggers_progressive_loadshed_retry`:
   - Pre-populate session with 14 messages including large old `ToolResult` / `ToolUse` payloads.
   - Mock provider returns `ProviderError::Server("500: oellm runtime failed: inference_failed (-4)")` twice, then succeeds on attempt 3.
   - With `ces_demo_mode_gate = Some(|| true)`: assert request 2 is strictly smaller than request 1, request 3 has fewer messages than request 2, and `agent.session().messages()` retains the full original history untouched.
   - With `ces_demo_mode_gate: None`: assert retry requests are sent unchanged.

- [ ] **Step 4: Run targeted `agent.rs` tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(reasoning_guard_trip_uses_short_reasoning|ces_demo_soft_budget_injects|ces_demo_oellm_inference_failed_triggers)'
```
Expected: all PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): wire CES Demo reasoning recovery, soft budget, and oellm load-shedding"
```

---

### Task 6: Format & Full Verification

- [ ] **Step 1: Format and run `just ci-fast`**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: all checks green.

- [ ] **Step 2: Run full `just ci` (or `just ci-merge` on `main`)**

Run (from `yi-agent-rs/`):
```bash
just ci
```
Expected: all checks green (0 warnings, 0 test failures).
