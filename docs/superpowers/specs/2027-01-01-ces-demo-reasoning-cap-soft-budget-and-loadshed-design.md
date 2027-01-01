# CES Demo Reasoning Cap, Soft Budget & oellm Load-Shedding Retry Design

**Date:** 2027-01-01
**Scope:** `yi-agent-core`
**Gate:** Strictly active **only** when `ces_demo_enabled` is turned on (`StreamResilienceGate` / `CesDemoModeGate`, both wired to `yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled()`). Zero behavior change in normal (non-CES Demo) mode.

---

## 1. Problem & Empirical Evidence

In the 20-run full regression on `yi-agent 0.1.31-dev+a9d6bf778` across 5 boards (10 cases x 2 rounds; 17/20 pass, Office 12/12, `c4` 2/2, `c18` 2/2), all 3 failures occurred on heavy 3D game tasks (`c1` R02, `c32` R01, `c32` rerun). None failed to produce working code (`index.html`, `src/main.js`, and `.qa/*.png` were all generated); all 3 ran **31–38 internal turns (`msg_count = 61..75`, 37–48 minutes)** in open-ended visual polishing loops and hit late-stage failure modes:

1. **Late runaway reasoning stream (`c32` R01, T37):** Emitted `total_events=16001, reasoning_events=16001, text_events=0`, burning ~6 minutes before hitting the 16,000-event guard and triggering `server_abort`.
2. **Unbounded visual QA & turn sprawl (`c1` R02: 35 turns / 24 stale evictions; `c32` R01: 38 turns / 10 `.qa/*.png`; `c32` rerun: 31 turns / ad-hoc `qa-states.cjs` capturing 9 state screenshots):** Successful `c1` R01 finished in 26 turns; runs exceeding ~30 turns exhausted wall-clock budgets or hit board instability.
3. **Long-context `oellm runtime failed: inference_failed (-4)` (`c32` rerun, T31, `msg_count=61`):** Retried the identical huge frozen request 3 times; all 3 retries failed instantaneously with `-4` and aborted the run.

---

## 2. Goals & Non-Goals

### Goals
1. **Tighten pure-reasoning stream guard to `6,000` events (CES Demo only):** Add `max_reasoning_events_per_turn = 6_000` in `StreamResilienceConfig::ces_demo_default()` while preserving `max_events_per_turn = 16_000` for legitimate large-file `tool_delta` writes. Pair reasoning guard trips with a targeted short-reasoning recovery nudge and automatic step-down of `reasoning_effort` to `"low"` if currently higher.
2. **Cap visual QA to at most 4 rounds in `CES_DEMO_SYSTEM_PROMPT`:** Strengthen `ces_demo_convergence_section!()` with an explicit 4-round visual verification cap, clear stop criteria, and a prohibition on ad-hoc multi-state screenshot harnesses once checks pass.
3. **Runtime soft budget & countdown reminders (CES Demo only):** Track internal turn count and `view_image` QA rounds in `TurnState`; inject a merged ephemeral trailing user reminder when entering the wrap-up zone (`visual_qa_rounds` at 3 / >=4; `turn` at 18–21 / >=22) without polluting `Session` or UI.
4. **Progressive deterministic load-shedding retry for `inference_failed (-4)` (CES Demo only):** When `ProviderError::Server` reports `oellm runtime failed` / `inference_failed`, shed context progressively across retries (Level 1: truncate old large tool results/inputs & old images; Level 2: keep initial user prompt + bridge note + last 6 paired-safe messages; Level 3: last 4 paired-safe messages) on the outbound request copy only.

### Non-Goals
- Modifying `DEFAULT_SYSTEM_PROMPT` or any non-CES Demo retry, stream-guard, or request-building behavior.
- Mutating persisted `Session` history or `.jsonl` transcripts during soft-budget reminders or load-shedding retries.
- Adding a hard turn kill below `AgentConfig::max_turns` (soft budget guides graceful delivery rather than truncating mid-edit).

---

## 3. Architecture & Detailed Design

### 3.1 Item 1: Pure-Reasoning Stream Guard (`stream_guard.rs` + `agent.rs`)

#### `StreamResilienceConfig` & `StreamGuard` (`yi-agent-core/src/stream_guard.rs`)
- Add field to `StreamResilienceConfig`:
  ```rust
  /// Soft cap on reasoning-only (`ReasoningDelta`) events in a single turn.
  /// Kept lower than `max_events_per_turn` so runaway thinking loops abort
  /// early without penalizing legitimate large-file `ToolUseDelta` writes.
  pub max_reasoning_events_per_turn: u64,
  ```
  - `StreamResilienceConfig::disabled()`: `max_reasoning_events_per_turn: 6_000` (inactive because `enabled: false`).
  - `StreamResilienceConfig::ces_demo_default()`: `enabled: true`, inherits `max_reasoning_events_per_turn: 6_000` and `max_events_per_turn: 16_000`.
- Add variant to `StreamGuardTrip`:
  ```rust
  MaxReasoningEventsExceeded {
      reasoning_events: u64,
      limit: u64,
  },
  ```
- In `StreamGuard`:
  - Track `reasoning_events: u64` (initialized to `0`).
  - Inside `observe(&mut self, event: &ProviderEvent)`:
    - Increment `self.events` and check `max_events_per_turn` as before.
    - When `event` is `ProviderEvent::ReasoningDelta { .. }`, increment `self.reasoning_events`; if `self.reasoning_events > self.config.max_reasoning_events_per_turn`, immediately return `Some(StreamGuardTrip::MaxReasoningEventsExceeded { reasoning_events: self.reasoning_events, limit: self.config.max_reasoning_events_per_turn })`.

#### Reasoning Recovery Nudge & Effort Step-Down (`yi-agent-core/src/agent.rs`)
- Add `REASONING_RECOVERY_NUDGE_TEXT`:
  `"[System recovery notice] Your previous response was aborted because its internal reasoning exceeded the budget or entered a repetition loop. Stop over-analyzing immediately, keep reasoning ultra-brief, and emit the next concrete tool call or final delivery summary now."`
- In `think_phase`, when `StreamEnd::GuardTripped(trip)` triggers corrective retry:
  - If `matches!(trip, StreamGuardTrip::MaxReasoningEventsExceeded { .. } | StreamGuardTrip::RepetitionLoop { channel: StreamGuardChannel::Reasoning, .. })`:
    - Use `REASONING_RECOVERY_NUDGE_TEXT` instead of generic `CORRECTIVE_NUDGE_TEXT`.
    - Set an attempt-local flag `lower_reasoning_effort = true`; when building `request_for_attempt`, if `cloned.params.reasoning_effort` is `Some(ref eff)` and `!eff.eq_ignore_ascii_case("low")`, set `cloned.params.reasoning_effort = Some("low".to_string())`. (If already `"low"` or `None`, leave unchanged.)

---

### 3.2 Item 2: Visual QA Cap in `CES_DEMO_SYSTEM_PROMPT` (`system_prompt.rs`)

Update `ces_demo_convergence_section!()` in `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` (only concatenated into `CES_DEMO_SYSTEM_PROMPT`; `DEFAULT_SYSTEM_PROMPT` remains byte-for-byte identical):

- Keep the existing requirement to capture and inspect a real screenshot with `view_image` and never judge visual output from an earlier screenshot after edits.
- Tighten the convergence rule:
  - Cap visual verification (`view_image` inspection rounds) to **at most 4 rounds total** for the entire task.
  - Explicit stop criterion: once automated verification passes and screenshots confirm core functionality with no glaring visual defects (blank screen, clipping, broken layout, unreadable text), **stop visual tuning and deliver immediately**.
  - Explicitly prohibit writing ad-hoc multi-state screenshot harnesses (such as `qa-states.cjs`) or entering endless micro-tuning passes after checks already pass.

---

### 3.3 Item 3: Runtime Soft Budget + Countdown Reminder (`ces_demo_budget.rs` + `agent.rs`)

#### New Module: `yi-agent-rs/crates/yi-agent-core/src/ces_demo_budget.rs`
Pure, easily unit-tested module (`pub(crate)`):

```rust
pub(crate) const CES_DEMO_MAX_VISUAL_QA_ROUNDS: u32 = 4;
pub(crate) const CES_DEMO_TURN_WARN_START: u32 = 18;
pub(crate) const CES_DEMO_TURN_WRAP_UP: u32 = 22;
pub(crate) const CES_DEMO_TURN_SOFT_TARGET: u32 = 25;

/// Build an optional ephemeral wrap-up / countdown reminder for CES Demo mode.
/// Returns `None` when both turn count and visual QA rounds are below warning
/// thresholds.
pub(crate) fn build_soft_budget_reminder(
    turn: u32,
    visual_qa_rounds: u32,
) -> Option<String>
```

Reminder rules (combining both signals cleanly into one concise `[System budget notice]` message when both are active):
- **Visual QA component:**
  - `visual_qa_rounds == 3`: `"Visual verification budget: 3/4 rounds used (1 round remaining). Fix only glaring defects, verify once, then deliver."`
  - `visual_qa_rounds >= 4`: `"Visual verification budget exhausted (4/4 rounds used). Do not capture more screenshots or start further visual polish; finalize and deliver your verified result now."`
- **Turn countdown component:**
  - `turn` in `18..22`: `"Turn budget countdown: turn {turn}/25 ({remaining} turns left before wrap-up). Prioritize final verification and delivery; avoid extra polish passes."`
  - `turn >= 22`: `"Turn budget critical: turn {turn}/25. Wrap up immediately — run final verification if needed and deliver your completed result now; do not start new polish passes."`

#### Integration in `agent.rs`
- Add `visual_qa_rounds: u32` (default `0`) to `TurnState`.
- In `run_loop`, after `act_phase` produces `tool_uses` (or right before `act_phase` while `tool_uses` is in scope): if any tool call in this turn has `name == "view_image"`, increment `state.visual_qa_rounds = state.visual_qa_rounds.saturating_add(1)` (multiple parallel `view_image` calls in one turn count as 1 round).
- In `think_phase`, when `effective.is_ces_demo_mode_active()` is `true`:
  - Call `build_soft_budget_reminder(turn, state.visual_qa_rounds)`.
  - If `Some(reminder)`, attach it strictly to `request_for_attempt` (the outbound cloned request):
    - If no `ephemeral_suffix` is active, append `Message::user(reminder)`.
    - If `ephemeral_suffix` is already active (e.g., corrective retry or dangling-promise nudge), combine the reminder and nudge text into a single trailing `Message::user(...)` so consecutive `Role::User` messages are never produced.
  - Never persist to `state.messages` or `ctx.session`, and never emit a UI user-message event.

---

### 3.4 Item 4: Load-Shedding Retry for `oellm runtime failed: inference_failed (-4)` (`ces_demo_loadshed.rs` + `agent.rs`)

#### New Module: `yi-agent-rs/crates/yi-agent-core/src/ces_demo_loadshed.rs`
Pure, deterministic, zero-network load-shedder (`pub(crate)`):

```rust
/// Returns `true` when `error` is a server-side oellm inference failure
/// (`inference_failed` / `oellm runtime failed`) that warrants context
/// load-shedding before retrying.
pub(crate) fn is_oellm_inference_failed(error: &ProviderError) -> bool

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LoadShedStats {
    pub level: u8,
    pub messages_before: usize,
    pub messages_after: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
}

/// Produce a progressively lighter copy of `messages` for retry attempt `level`
/// (`1` = old tool payload shedding, `2` = keep initial prompt + last 6 paired
/// messages, `>= 3` = keep initial prompt + last 4 paired messages).
///
/// Guarantees:
/// - Never mutates caller's `Session` or original messages.
/// - Always preserves the first `Role::User` message (original task prompt) if present.
/// - Never leaves an orphaned `Role::Tool` message without its preceding
///   `Role::Assistant` `ToolUse` message, and never leaves a trailing unpaired
///   `ToolUse` inside the cut boundary.
pub(crate) fn shed_messages_for_inference_retry(
    messages: &[Message],
    level: u8,
) -> (Vec<Message>, LoadShedStats)
```

#### Progressive Shedding Levels
- **Level 1 (Old Tool Payload Shedding):**
  - Keep `messages[0]` (initial user prompt) and the tail `K = 8` messages intact.
  - For every intermediate message in `1..tail_start`:
    - `ContentBlock::ToolResult { content, .. }`:
      - Truncate any `ContentBlock::Text(s)` longer than 400 chars to `head(200) + "\n[... truncated for inference recovery ...]\n" + tail(100)` (char-boundary safe!).
      - Replace any `ContentBlock::Image { .. }` with `ContentBlock::Text("[Image omitted for inference recovery]".into())`.
    - `ContentBlock::ToolUse { name, input, .. }`:
      - If `serde_json::to_string(input)` exceeds 600 chars, replace `input` with a compact JSON object `{"_omitted": "large tool input omitted for inference recovery", "tool": name, "path": <preserved if string field "path" exists>}`.
- **Level 2 (Aggressive History Pruning — Tail 6):**
  - Preserve `messages[0]` (if `Role::User`).
  - Find the earliest safe tail boundary `tail_start >= messages.len().saturating_sub(6)` such that `messages[tail_start].role != Role::Tool` (never orphan a `Role::Tool` result).
  - If `tail_start > 1`, insert a synthetic `Role::Assistant` / `Role::User` bridge note (respecting role alternation with `messages[0]` and `messages[tail_start]`):
    `"[System recovery notice] Earlier intermediate turns were omitted to recover from a model runtime memory/context error. Inspect workspace files if needed and finish delivering the task."`
  - Append `messages[tail_start..]` (with Level 1 payload shedding applied to any non-last message in the tail only if `level >= 3`).
- **Level 3 (Minimal Tail — Tail 4):**
  - Same as Level 2 with `K = 4` paired-safe tail messages.

#### Integration in `think_phase` (`agent.rs`)
- Track `let mut inference_loadshed_level: u8 = 0;` inside `think_phase`.
- In **both** `ConsumeOutcome::Drained(attempt, lease)` (when `attempt.end` is `StreamEnd::Failed(ref err)`) and `ConsumeOutcome::Rejected(ref error, lease)`:
  - When `effective.is_ces_demo_mode_active()` and `is_oellm_inference_failed(err)` and `handle_think_retry` decides `RetryDecision::Retry`:
    - Increment `inference_loadshed_level = inference_loadshed_level.saturating_add(1)`.
    - Log `tracing::warn!` with `level`, `messages_before`, `messages_after`, `bytes_before`, `bytes_after`.
- When constructing `request_for_attempt`:
  - If `inference_loadshed_level > 0`, apply `shed_messages_for_inference_retry(&base.messages, inference_loadshed_level)` to the cloned request **before** appending any ephemeral budget reminder / nudge.
  - Because `handle_think_retry`'s existing `provider_error_retry_limit` (3) bounds retries, `inference_loadshed_level` naturally steps `1 -> 2 -> 3` and never loops infinitely.

---

## 4. Verification & Test Plan

### Unit Tests (`yi-agent-core`)
1. `stream_guard.rs`:
   - `ces_demo_default_caps_reasoning_events_at_6000_while_keeping_total_16000`
   - `max_reasoning_events_trips_after_limit_without_affecting_tool_deltas`
   - `disabled_guard_never_trips_on_reasoning_events`
2. `system_prompt.rs`:
   - Update/extend `ces_demo_system_prompt_includes_convergence_and_no_dangling_promise_rules` to assert the 4-round visual QA cap, stop criteria, and prohibition of ad-hoc multi-state QA scripts in `CES_DEMO_SYSTEM_PROMPT` and their absence in `DEFAULT_SYSTEM_PROMPT`.
3. `ces_demo_budget.rs`:
   - Matrix tests covering: below thresholds -> `None`, `visual_qa_rounds == 3`, `visual_qa_rounds >= 4`, `turn == 17` -> `None`, `turn == 18`, `turn == 22`, and combined `turn >= 22 && visual_qa_rounds >= 4` producing a single merged notice.
4. `ces_demo_loadshed.rs`:
   - `is_oellm_inference_failed_matches_server_errors_only`
   - `level_1_truncates_old_large_tool_results_and_inputs_keeping_prompt_and_tail` (including multi-byte UTF-8 char boundary safety)
   - `level_2_and_3_prune_history_preserving_tool_pairing_and_initial_prompt`
   - `short_histories_do_not_panic_or_corrupt_messages`
5. `agent.rs`:
   - `reasoning_guard_trip_uses_short_reasoning_nudge_and_steps_down_effort_to_low`
   - `ces_demo_soft_budget_injects_ephemeral_reminder_without_polluting_session` (verifying parallel `view_image` in one turn counts as 1 round, and gate off injects nothing)
   - `ces_demo_oellm_inference_failed_triggers_progressive_loadshed_retry` (verifying retry 1/2/3 send progressively smaller `ProviderRequest`s while `Session` remains untouched; gate off resends unchanged)

### CI Gates
- In `yi-agent-rs/`: `cargo fmt --all`, `just ci-fast`, and `just ci-merge` on `main`.
