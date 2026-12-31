# CES Demo Anti-Loop & Dangling EndTurn Mitigation Design

**Date:** 2026-12-31
**Scope:** `yi-agent-core`, `yi-agent-runtime`
**Gate:** Strictly active **only** when `ces_demo_enabled` is turned on (`yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled()`). Zero behavior change in normal (non-CES Demo) mode.

---

## 1. Problem & Empirical Evidence

Across 26 real-window E2E runs (`codex-ces`: `20261231_001418` 10 runs + `20261231_160531_coding01-04_4r` 16 runs on `qwen3_8_flash_next_125b`), two agent-loop failure modes caused timeouts or broken deliveries:

### 1.1 Stale Screenshot Blind-Rewrite Loop (3 timeout failures)

In `case_c4_20261231_162209` (1200s timeout), `case_c1_20261231_163849` (2400s timeout), and `case_c32_20261231_163915` (2400s timeout):

- Automated checks (`ces-web-check`) already passed (`ok: true, errors: []`), and the model called `view_image` once.
- The model then edited code (`write`/`edit`) 7–12 consecutive turns without re-running verification or calling `view_image` again, burning 88%–96.7% of wall-clock time in streaming generation until killed by timeout.
- **Root cause in `yi-agent`:**
  1. `yi-agent-llm/src/openai/types.rs` converts images inside `Role::Tool` (`ToolResult`) into a trailing **bare `role: "user"` image message** (`content: [{ type: "image_url", ... }]`) with no framing text.
  2. `CES_DEMO_MAX_HISTORY_IMAGES = 1` only trims when image count exceeds 1; it never invalidates a single retained tool screenshot after subsequent file edits.
  3. Inspecting `<think>` traces in `threads.db` / `.partial.json` confirms the model repeatedly misinterprets the retained old tool screenshot as *"the user just sent me a fresh screenshot showing the exact same bug"*, triggering an open-ended blind rewrite loop.

### 1.2 Dangling-Promise / Premature `EndTurn` (2 observed failures across 26 runs)

Analysis of all 148 non-empty progress narrations across the 26 E2E runs shows:
- **88.5% (131/148)** follow a two-part structure: an observation/status statement (49.3% start with `The screenshot/render/check/scene...`) followed by a **final sentence declaring the next action** (`Let me <verb>...`, `Now I'll ...`, `Now let me ...`, `I'll ...`).
- Median length is 197 chars (p75 = 290 chars, max = 604 chars); 99.1% end with a period `.`.
- Two runs emitted a classic progress narration **without any `tool_use`**, causing `agent.rs` (`if tool_uses.is_empty()`) to immediately finish with `Done(EndTurn)`:
  - `case_c32_20261231_001418`: `"The screenshot shows the booster is off-screen (spawned too high) and the scene is still too dark. Let me fix the spawn height, camera framing, and brightness comprehensively."`
  - `case_c32_20261231_162213`: `"...confirmed Space braking works (speed went from 14 down to -13).\n\nNow I'll enhance the game with better golden-hour lighting, more detailed booster geometry, improved failure physics, and a more complete replay system."`

---

## 2. Goals & Non-Goals

### Goals
1. **Stale tool screenshot eviction (CES Demo only):** Invalidate tool-returned screenshots (`Role::Tool` -> `ToolResult` -> `Image`) in the outbound request copy once a subsequent successful file mutation (`write` or `edit`) has occurred, replacing them with an explicit stale-image placeholder so the OpenAI converter emits no trailing bare `role: "user"` image message.
2. **CES Demo system prompt hardening:** Add concise, targeted rules to `CES_DEMO_SYSTEM_PROMPT` covering verification-driven convergence (bounded polish iterations after checks pass) and all 6 dangling-promise / premature-`EndTurn` patterns.
3. **Runtime dangling-promise continuation nudge (CES Demo only, defense-in-depth):** Detect high-precision dangling-promise `EndTurn` outputs (no `tool_use`) inside `think_phase` before committing to `Session`, and perform at most **1** ephemeral corrective retry per turn so the model either invokes the promised tool(s) or delivers a clean final summary.

### Non-Goals
- Reasoning budget / `reasoning_effort`-linked stream-guard caps (explicitly deferred to a separate effort).
- Changing `DEFAULT_SYSTEM_PROMPT`, `Session` persistence format, `.jsonl` transcript files, or non-CES Demo OpenAI message serialization.

---

## 3. Architecture & Detailed Design

### 3.1 Live Gate Plumbing (CES Demo Only)

Reuse the established live-gate pattern already used by `AgentConfig::stream_resilience_gate`:

- In `yi-agent-core/src/agent.rs`, add a lightweight live gate field on `AgentConfig` (default `None` = disabled):
  - `pub ces_demo_guard_gate: Option<CesDemoGuardGate>` (or reuse/alias `Arc<dyn Fn() -> bool + Send + Sync>` wrapped in a small `Clone` + `Debug` struct, e.g., `CesDemoGate` or reuse `StreamResilienceGate`? Defining a dedicated `CesDemoModeGate` or `pub stale_tool_image_gate` / `ces_demo_mode_gate` keeps semantics explicit; a single `pub ces_demo_mode_gate: Option<CesDemoModeGate>` on `AgentConfig` can gate both stale-screenshot eviction and dangling-promise continuation cleanly).
  - Helper method on `AgentConfig`: `pub(crate) fn is_ces_demo_mode_active(&self) -> bool` returning `self.ces_demo_mode_gate.as_ref().is_some_and(|g| g.is_enabled())`.
- In `yi-agent-runtime/src/bootstrap.rs` (`build_agent_config`), wire:
  ```rust
  ces_demo_mode_gate: Some(yi_agent_core::CesDemoModeGate::new(
      crate::ces_demo_gate::is_process_ces_demo_enabled,
  )),
  ```
- Because the gate is evaluated live at each `think_phase` safe point, toggling CES Demo mode in Settings takes effect on the very next provider request without rebuilding the session.

---

### 3.2 Feature 1: Stale Tool Screenshot Eviction

#### Location
`yi-agent-rs/crates/yi-agent-core/src/image_projection.rs` + call site in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`.

#### Function Signature
```rust
/// Replaces `ContentBlock::Image` entries inside `Role::Tool` (`ToolResult`)
/// messages that precede the latest successful file-mutating tool call
/// (`write` / `edit`) with an explicit stale-screenshot text placeholder.
///
/// User-uploaded images (`Role::User`) and screenshots captured *after* the
/// latest file mutation are never touched.
///
/// Returns the number of stale tool images evicted.
pub fn evict_stale_tool_images(messages: &mut [Message]) -> usize
```

#### Algorithm
1. **Locate the latest successful file mutation (`last_mutation_idx: Option<usize>`):**
   - Walk `messages` with index `i`.
   - When `messages[i].role == Role::Assistant`, collect `tool_use_id`s of any `ContentBlock::ToolUse { id, name, .. }` where `name` is `"write"` or `"edit"`.
   - Check the corresponding `ToolResult` (in subsequent `Role::Tool` message `j > i` matching `tool_use_id`):
     - If found with `is_error == false`, update `last_mutation_idx = Some(j)`.
     - If found with `is_error == true`, ignore it (a failed `edit` did not modify files, so the current screenshot is still valid).
     - If no `ToolResult` exists yet (defensive edge case), ignore it.
   - If `last_mutation_idx` is `None`, return `0` immediately.
2. **Evict older tool-result images:**
   - For each message at index `m < last_mutation_idx`:
     - Only inspect `Role::Tool` messages.
     - Inside each `ContentBlock::ToolResult { content, .. }`, iterate over `content` blocks.
     - For every `ContentBlock::Image { path, .. }`, replace the block in-place with `ContentBlock::Text(stale_screenshot_placeholder(path.as_deref()))` and increment `evicted`.
3. **Placeholder wording:**
   - With `path`:
     `[Stale screenshot omitted: {path} — files were modified after this image was captured. Do not critique or infer the current visual state from it; re-run build/verification and call view_image on a freshly captured screenshot first.]`
   - Without `path`:
     `[Stale screenshot omitted — files were modified after this image was captured. Do not critique or infer the current visual state from it; re-run build/verification and call view_image on a freshly captured screenshot first.]`

#### Integration in `agent.rs`
In `prepare_think_request` (right **before** `image_projection::project_with(&request_messages, ...)`):
- If `effective.is_ces_demo_mode_active()`:
  - Call `let stale_evicted = crate::image_projection::evict_stale_tool_images(&mut request_messages);`
  - If `stale_evicted > 0`, emit `tracing::info!(stale_evicted, turn, "evicted stale tool screenshots after file mutation");`.
- **Why before `project_with` and outside `ProjectionStep`:**
  1. Evicted stale screenshots do not consume the `CES_DEMO_MAX_HISTORY_IMAGES = 1` quota, so a user-uploaded reference image in `Role::User` is preserved.
  2. Does not alter `ProjectionStep` or trigger misleading `"请求体 ...（省略 N 张历史图片）"` UI notices on every edit turn.
  3. Operates strictly on the cloned `request_messages`; `state.messages` and persisted `.jsonl` remain verbatim.

#### Downstream Effect on OpenAI Wire Format
Because `ContentBlock::Image` inside `ToolResult` is replaced with `ContentBlock::Text`, `yi-agent-llm/src/openai/types.rs` produces `pending_images = []` for that tool message and emits **no** trailing bare `role: "user"` image message.

---

### 3.3 Feature 2: `CES_DEMO_SYSTEM_PROMPT` Convergence & Anti-Dangling-Promise Rules

#### Location
`yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`

#### Structure
Add a CES-Demo-only macro `ces_demo_convergence_section!()` concatenated **only** into `CES_DEMO_SYSTEM_PROMPT` (`DEFAULT_SYSTEM_PROMPT` remains byte-for-byte identical):

```rust
macro_rules! ces_demo_convergence_section {
    () => {
        r#"

Verification convergence:
- After modifying files, never critique or judge the visual output from an earlier screenshot; always re-run the build/check and call view_image on a freshly captured screenshot first.
- Once automated checks pass and a fresh screenshot confirms the core requirements and visual quality, do at most 1-2 targeted polish passes (each followed by verification), then stop and deliver. Do not enter open-ended tuning loops.

Turn completion (no dangling promises):
- A response with no tool calls immediately ends your turn. If your response announces, implies, or narrates any next step — such as future plans ("Now I'll...", "Next, I will...", "Let me...", "I'm going to...", "接下来我将..."), in-progress narration ("Updating...", "Running...", "正在..."), a mid-task diagnostic/status update, or a list of remaining fixes/enhancements — you MUST invoke the corresponding tool call(s) in the same response.
- Never stop mid-task expecting another automatic turn, and do not pause to ask whether to proceed unless the next action is genuinely risky or irreversible.
- When ending a turn without tool calls, write a self-contained final summary covering only what has already been completed and verified; never end with unexecuted commitments, pending TODOs, or trailing follow-up promises."#
    };
}
```

#### Coverage of All 6 Dangling-Promise Cases
1. Unexecuted next-step announcement (`"Now I'll..."`, `"Let me..."`, `"Next, I will..."`, `"接下来我将..."`) -> covered.
2. Mid-task status/diagnostic update without tool call -> covered.
3. Unacted TODO / remaining fixes list -> covered.
4. Phantom / in-progress narrated action (`"Updating..."`, `"Running..."`, `"正在..."`) -> covered.
5. Mixed completion + trailing enhancement promise (`c32 R03`) -> covered.
6. Unnecessary mid-task hand-off asking permission to continue -> covered.

---

### 3.4 Feature 2b: Runtime Dangling-Promise Detector & Bounded Ephemeral Retry (CES Demo Only)

Prompting alone is not 100% foolproof on 125B models. As defense-in-depth (strictly gated on `effective.is_ces_demo_mode_active()`), add a small, precision-first detector and single-shot ephemeral retry inside `think_phase`.

#### Detector Module
New cohesive helper module `yi-agent-rs/crates/yi-agent-core/src/dangling_promise.rs` (exported `pub(crate)`):

```rust
pub(crate) const DANGLING_PROMISE_NUDGE_TEXT: &str = "\
Your previous message announced or implied a next step without invoking any tool, which would end the turn prematurely. \
Either invoke the required tool call(s) now to carry out that step, or — if all work is already complete and verified — \
reply with a concise final summary covering only completed work and no unexecuted promises.";

/// Returns `true` when an assistant response containing no tool calls looks
/// like a dangling progress narration / unexecuted next-step promise rather
/// than a finished final answer.
pub(crate) fn is_dangling_promise_content(content: &[ContentBlock]) -> bool
```

#### Precision-First Matching Rules (`is_dangling_promise_text(text: &str) -> bool`)
Designed directly from the 26-run empirical dataset to maximize precision (zero false positives on real final answers):

1. **No tool calls:** Caller checks `content` has zero `ContentBlock::ToolUse` blocks.
2. **Collect visible text:** Concatenate `ContentBlock::Text` blocks and `.trim()`. If empty, return `false`.
3. **Length & structure guards:**
   - If `text.chars().count() > 800`, return `false` (empirical progress narration p75 = 290, max = 604; structured final deliverables are longer).
   - If `text` contains a fenced code block (`"```"`) or markdown section heading (`"\n## "` / `"\n### "` / starts with `"## "` / `"### "`), return `false`.
4. **Extract final non-empty sentence/clause:**
   - Split on sentence terminators (`.`, `!`, `?`, `。`, `！`, `？`, `\n`), trim whitespace and surrounding quotes/markdown emphasis (`*`, `` ` ``, `"`, `'`), and take the last non-empty segment, lowercased.
5. **Explicit polite-closing exclusions (prevent false positives):**
   - If the final sentence starts with `"let me know"`, `"feel free to"`, `"please let me know"`, `"if you'd like"`, `"if you want"`, `"如需"`, `"如果你需要"`, return `false`.
6. **Next-step action-intent prefixes on the final sentence:**
   - English first-person intent:
     - `"let me "` / `"now let me "` / `"first, let me "` / `"first let me "` / `"next, let me "` / `"next let me "`
     - `"now i'll "` / `"now i will "` / `"i'll now "` / `"i will now "`
     - `"next, i'll "` / `"next i'll "` / `"next, i will "` / `"next i will "`
     - `"i'm going to "` / `"i am going to "` / `"now i'm going to "`
     - `"i'll "` / `"i will "` followed by an action verb (`start`, `fix`, `update`, `edit`, `rewrite`, `write`, `create`, `build`, `rebuild`, `run`, `check`, `verify`, `inspect`, `read`, `examine`, `enhance`, `improve`, `adjust`, `refine`, `add`, `remove`, `refactor`, `test`, `proceed`, `continue`, `open`, `pull`, `set`)
     - `"let's "` / `"now let's "` followed by an action verb from the same list
   - English in-progress phantom narration (final sentence with no tool call):
     - `"updating "` / `"rebuilding "` / `"running "` / `"checking "` / `"verifying "` / `"fixing "` / `"creating "` / `"writing "` / `"editing "` / `"applying "`
   - Chinese next-step intent / phantom narration:
     - `"接下来我将"` / `"接下来我会"` / `"接下来我来"` / `"接下来我先"` / `"下面我来"` / `"下面我将"` / `"我现在就"` / `"我现在去"` / `"让我先"` / `"让我来"` / `"下一步我将"` / `"下一步我来"` / `"正在为您"` / `"正在重新"` / `"正在修改"` / `"正在运行"` / `"正在构建"`

#### Integration in `think_phase` (`agent.rs`)
- Track `let mut dangling_promise_retries: u32 = 0;` inside `think_phase` (budget: **max 1** per turn).
- When `attempt.end == StreamEnd::Stopped(StopReason::EndTurn)` and `effective.is_ces_demo_mode_active()` and `dangling_promise_retries < 1` and `crate::dangling_promise::is_dangling_promise_content(&attempt.content)`:
  - Increment `dangling_promise_retries += 1`.
  - Log `tracing::warn!(turn, call_seq, "detected dangling-promise EndTurn without tool calls; retrying with ephemeral nudge")`.
  - Build the ephemeral continuation suffix for the next attempt's cloned request: append the uncommitted assistant text (as `Message::assistant(...)`) + `Message::user(DANGLING_PROMISE_NUDGE_TEXT)` **only on the cloned `ProviderRequest`** for the retry attempt.
  - Do **not** commit the dangling attempt to `state.messages` or `ctx.session`, and do **not** emit a synthetic user message event.
  - Continue the retry loop cleanly.
- If the retry also ends without tool calls (even if still matching), `dangling_promise_retries == 1` stops further retries and commits normally — zero risk of infinite retry loops.

---

## 4. Verification & Test Plan

### Unit Tests (`yi-agent-core`)
1. `image_projection.rs`:
   - `evict_stale_tool_images_noop_without_mutations`: `view_image` only -> returns 0, image preserved.
   - `evict_stale_tool_images_evicts_after_write_or_edit`: `view_image` -> `write`/`edit` (`is_error: false`) -> returns 1, replaced with stale placeholder containing path; subsequent `OpenaiRequest::from` produces zero trailing `role: "user"` image messages.
   - `evict_stale_tool_images_ignores_failed_edit`: `view_image` -> `edit` (`is_error: true`) -> returns 0, screenshot preserved.
   - `evict_stale_tool_images_keeps_fresh_screenshot_after_edit`: `view_image(old)` -> `edit(ok)` -> `view_image(new)` -> evicts `old`, keeps `new`.
   - `evict_stale_tool_images_never_evicts_user_uploaded_images`: `Role::User` image -> `write(ok)` -> returns 0, user image preserved.
   - `evict_stale_tool_images_frees_quota_before_max_images`: `Role::User` image + `Role::Tool` old screenshot + `edit(ok)` with `max_images: Some(1)` -> old screenshot evicted first, user image survives `project_with`.
2. `system_prompt.rs`:
   - `ces_demo_system_prompt_includes_convergence_and_no_dangling_promise_rules`: asserts new sections present in `CES_DEMO_SYSTEM_PROMPT` and absent from `DEFAULT_SYSTEM_PROMPT`.
3. `dangling_promise.rs`:
   - Real E2E positive cases: `case_c32_20261231_001418` (`Let me fix...`), `case_c32_20261231_162213` (`Now I'll enhance...`), plus Chinese (`接下来我将修改...`), in-progress (`Rebuilding and verifying now.`), and `I'm going to...`.
   - Negative cases (must NOT trigger): real E2E final summaries (`c18`, `c1`, `c4` passing runs), polite closings (`"Let me know if you need any further changes."`), messages containing `ToolUse`, long structured reports (>800 chars or with `## ` / code fences), and empty text.
4. `agent.rs`:
   - `ces_demo_gate_controls_stale_tool_image_eviction`: with gate off, old tool screenshot is sent; with gate on, old tool screenshot is replaced with stale placeholder while `Session` history stays intact.
   - `ces_demo_gate_retries_dangling_promise_once_with_ephemeral_nudge`: with gate on, dangling `EndTurn` triggers exactly 1 retry carrying the ephemeral nudge (never persisted in `Session`), and if the model calls a tool on retry the loop proceeds normally; with gate off, `EndTurn` finishes immediately with no retry.

### Unit Tests (`yi-agent-runtime`)
5. `bootstrap.rs`:
   - Verify `build_agent_config` wires `ces_demo_mode_gate` to `is_process_ces_demo_enabled()` and reflects live toggles (`CesDemoGateGuard`).

### CI Gates
- In `yi-agent-rs/`: `cargo fmt --all`, `just ci-fast`, and before/after merge `just ci`.
