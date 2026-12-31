# CES Demo Anti-Loop & Dangling EndTurn Mitigation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate CES Demo blind-rewrite timeout loops (caused by stale tool screenshots lingering as bare `role: "user"` images after file edits) and premature dangling-promise `EndTurn` exits, strictly gated on `ces_demo_enabled`.

**Architecture:**
1. Add `evict_stale_tool_images(&mut [Message]) -> usize` in `yi-agent-core/src/image_projection.rs` to replace `Role::Tool` (`ToolResult`) images predating the latest successful `write`/`edit` tool call with an explicit stale-screenshot placeholder before `project_with` runs.
2. Add CES-Demo-only convergence & no-dangling-promise rules to `CES_DEMO_SYSTEM_PROMPT` in `yi-agent-core/src/system_prompt.rs` (leaving `DEFAULT_SYSTEM_PROMPT` unchanged).
3. Add a precision-first `dangling_promise` detector module in `yi-agent-core/src/dangling_promise.rs` and wire a bounded (max 1 per turn) ephemeral continuation retry inside `think_phase` in `yi-agent-core/src/agent.rs`.
4. Gate both runtime behaviors behind a live `CesDemoModeGate` on `AgentConfig`, wired to `yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled` in `yi-agent-runtime/src/bootstrap.rs`.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-llm`), `cargo nextest`, `just ci-fast`, `just ci`.

**Design Spec:** [Spec](../specs/2026-12-31-ces-demo-anti-loop-and-dangling-endturn-design.md)

---

### Task 1: Stale Tool Screenshot Eviction (`image_projection.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs`

- [ ] **Step 1: Write failing unit tests for `evict_stale_tool_images`**

Add tests in `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs` (`mod tests`) covering:
1. `evict_stale_tool_images_noop_without_mutations`: `view_image` tool result with no later `write`/`edit` returns `0` and leaves `ContentBlock::Image` intact.
2. `evict_stale_tool_images_evicts_after_write_and_edit`: `view_image` tool result (with and without `path`) followed by `Assistant(ToolUse("write" | "edit"))` + `Tool(ToolResult { is_error: false })` returns `1` and replaces the image with `ContentBlock::Text` containing `"Stale screenshot omitted"` and the path (when present).
3. `evict_stale_tool_images_ignores_failed_mutation`: `view_image` followed by `Assistant(ToolUse("edit"))` + `Tool(ToolResult { is_error: true })` returns `0` and keeps the image.
4. `evict_stale_tool_images_keeps_fresh_screenshot_after_mutation`: `view_image(old)` -> `edit(ok)` -> `view_image(new)` evicts `old` (`returns 1`) and keeps `new`.
5. `evict_stale_tool_images_never_evicts_user_uploaded_images`: `Role::User` message containing `ContentBlock::Image` followed by `write(ok)` returns `0` and preserves the user image.
6. `evict_stale_tool_images_frees_max_images_quota_for_user_image`: `Role::User` image + `Role::Tool` old screenshot + `edit(ok)`; calling `evict_stale_tool_images` before `project(&msgs, &ProjectionLimits { max_images: Some(1), ..Default::default() })` keeps the user image intact.

- [ ] **Step 2: Run tests to verify failure**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(evict_stale_tool_images)'
```
Expected: compile failure (`evict_stale_tool_images` not yet defined).

- [ ] **Step 3: Implement `evict_stale_tool_images` in `image_projection.rs`**

Add `stale_screenshot_placeholder(path: Option<&str>) -> String`, `is_file_mutating_tool(name: &str) -> bool` (`matches!(name, "write" | "edit")`), and `pub fn evict_stale_tool_images(messages: &mut [Message]) -> usize`:
- Scan `messages` to collect all `tool_use_id`s from `Role::Assistant` `ContentBlock::ToolUse` where `is_file_mutating_tool(name)`.
- Scan `Role::Tool` messages to find the highest message index `j` containing a `ContentBlock::ToolResult { tool_use_id, is_error: false, .. }` whose `tool_use_id` is in the mutating set.
- If no such `j`, return `0`.
- For all `Role::Tool` messages at index `m < j`, replace every `ContentBlock::Image { path, .. }` inside `ContentBlock::ToolResult { content, .. }` with `ContentBlock::Text(stale_screenshot_placeholder(path.as_deref()))` and count replacements.

- [ ] **Step 4: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(evict_stale_tool_images)'
```
Expected: all 6 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/image_projection.rs
git commit -m "feat(core): add stale tool screenshot eviction helper"
```

---

### Task 2: CES Demo System Prompt Convergence & No-Dangling-Promise Rules (`system_prompt.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`

- [ ] **Step 1: Write failing unit tests in `system_prompt.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`:
- `ces_demo_system_prompt_includes_convergence_and_no_dangling_promise_rules`:
  - Asserts `CES_DEMO_SYSTEM_PROMPT` contains:
    - `"Verification convergence:"`
    - `"never critique or judge the visual output from an earlier screenshot"`
    - `"at most 1-2 targeted polish passes"`
    - `"Turn completion (no dangling promises):"`
    - `"A response with no tool calls immediately ends your turn"`
    - `"MUST invoke the corresponding tool call(s) in the same response"`
  - Asserts `DEFAULT_SYSTEM_PROMPT` does **not** contain `"Verification convergence:"` or `"Turn completion (no dangling promises):"`.

- [ ] **Step 2: Run test to verify failure**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_system_prompt_includes_convergence)'
```
Expected: FAIL.

- [ ] **Step 3: Add `ces_demo_convergence_section!()` to `CES_DEMO_SYSTEM_PROMPT`**

Define `macro_rules! ces_demo_convergence_section` per Spec Section 3.3 and append it to `CES_DEMO_SYSTEM_PROMPT` only. Leave `DEFAULT_SYSTEM_PROMPT` completely untouched.

- [ ] **Step 4: Run all prompt tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(system_prompt)'
```
Expected: all prompt tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs
git commit -m "feat(core): add convergence and anti-dangling-promise rules to CES Demo prompt"
```

---

### Task 3: Precision-First Dangling-Promise Detector (`dangling_promise.rs`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/dangling_promise.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`

- [ ] **Step 1: Register `pub(crate) mod dangling_promise;` in `lib.rs` and create `dangling_promise.rs` with failing tests first**

Write comprehensive unit tests inside `dangling_promise.rs`:
- Positive cases (must return `true`):
  - Exact E2E `case_c32_20261231_001418` text (`"The screenshot shows the booster is off-screen (spawned too high) and the scene is still too dark. Let me fix the spawn height, camera framing, and brightness comprehensively."`)
  - Exact E2E `case_c32_20261231_162213` text (`"...confirmed Space braking works (speed went from 14 down to -13).\n\nNow I'll enhance the game with better golden-hour lighting, more detailed booster geometry, improved failure physics, and a more complete replay system."`)
  - `"Now let me rebuild and check the desktop view."`
  - `"I'm going to update the shader parameters and re-verify."`
  - `"Next, I will run the test suite."`
  - `"Updating index.html and rebuilding now."`
  - `"检查已通过。接下来我将优化光照和相机视角。"`
  - `"让我先检查一下构建脚本。"`
- Negative cases (must return `false`):
  - Passing E2E final summaries (`"The game is built and verified. Here's what was created: ..."`, `"Done. The playable Three.js tabletop diorama is built and verified in this directory.\n\n## Final deliverable\n- [index.html](index.html)"`, `"The check passes with ok: true — peak RGB 247..."`)
  - Polite closing offers: `"All tests pass. Let me know if you need any further changes."`, `"Done! Please let me know if you'd like me to adjust anything."`
  - Messages containing `ContentBlock::ToolUse`
  - Empty or whitespace-only text
  - Long responses (>800 chars) or responses containing markdown headings (`## `) or fenced code blocks (` ``` `)

- [ ] **Step 2: Implement `DANGLING_PROMISE_NUDGE_TEXT`, `is_dangling_promise_content`, and `is_dangling_promise_text`**

Implement the exact rules from Spec Section 3.4:
- Guard against any `ContentBlock::ToolUse`.
- Trim, check non-empty, `<= 800` chars, no ` ``` `, no `## ` / `### ` headings.
- Extract the final non-empty sentence/clause (splitting on `.`, `!`, `?`, `。`, `！`, `？`, `\n`, trimming surrounding whitespace/quotes/markdown markers).
- Apply explicit polite-closing exclusions (`"let me know"`, `"please let me know"`, `"feel free to"`, `"if you'd like"`, `"if you want"`, `"如需"`, `"如果你需要"`).
- Match EN first-person next-step intent prefixes, EN in-progress phantom narration prefixes, and ZH next-step prefixes.

- [ ] **Step 3: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(dangling_promise)'
```
Expected: all tests PASS.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/dangling_promise.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add precision-first dangling-promise EndTurn detector"
```

---

### Task 4: Wire `CesDemoModeGate`, Stale-Image Eviction, and Ephemeral Dangling-Promise Retry in `agent.rs` + `bootstrap.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

- [ ] **Step 1: Add `CesDemoModeGate` to `yi-agent-core` and re-export from `lib.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
- Define `CesDemoModeGate` (wrapping `Arc<dyn Fn() -> bool + Send + Sync>`, implementing `Clone`, `Debug`, `pub fn new(f: impl Fn() -> bool + Send + Sync + 'static) -> Self`, `pub fn is_enabled(&self) -> bool`).
- Add `pub ces_demo_mode_gate: Option<CesDemoModeGate>` to `AgentConfig` (default `None`), include in `AgentConfig::fmt` (`Debug`), and add `pub(crate) fn is_ces_demo_mode_active(&self) -> bool`.
- Re-export `CesDemoModeGate` in `yi-agent-rs/crates/yi-agent-core/src/lib.rs`.

- [ ] **Step 2: Integrate stale tool screenshot eviction in `prepare_think_request` (`agent.rs`)**

Right before `crate::image_projection::project_with(&request_messages, ...)`:
```rust
if effective.is_ces_demo_mode_active() {
    let stale_evicted =
        crate::image_projection::evict_stale_tool_images(&mut request_messages);
    if stale_evicted > 0 {
        tracing::info!(
            stale_evicted,
            turn,
            "evicted stale tool screenshots after file mutation"
        );
    }
}
```

- [ ] **Step 3: Integrate bounded (max 1) ephemeral dangling-promise retry in `think_phase` (`agent.rs`)**

In `think_phase`:
- Allow the ephemeral retry suffix to carry either a single user nudge (`stream_resilience`) or an uncommitted assistant message + user nudge (`dangling_promise`), applied strictly to the cloned `ProviderRequest` for the retry attempt (never persisted to `state.messages` or `ctx.session`, never emitted as a user-message event).
- Track `let mut dangling_promise_retries: u32 = 0;`.
- Before committing `StreamEnd::Stopped(StopReason::EndTurn)`:
  - If `ctx.config.is_ces_demo_mode_active()` (sampled from the effective config snapshot) and `dangling_promise_retries < 1` and `crate::dangling_promise::is_dangling_promise_content(&attempt.content)`:
    - Increment `dangling_promise_retries += 1`.
    - Log `tracing::warn!(turn, call_seq, "detected dangling-promise EndTurn without tool calls; retrying with ephemeral nudge")`.
    - Set the ephemeral continuation suffix to `[Message::assistant(attempt.content), Message::user(DANGLING_PROMISE_NUDGE_TEXT)]` and `continue` the attempt loop without committing the dangling response.

- [ ] **Step 4: Wire `ces_demo_mode_gate` in `yi-agent-runtime/src/bootstrap.rs`**

In `build_agent_config` (`yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`), right next to `stream_resilience_gate`:
```rust
ces_demo_mode_gate: Some(yi_agent_core::CesDemoModeGate::new(
    crate::ces_demo_gate::is_process_ces_demo_enabled,
)),
```

- [ ] **Step 5: Write integration unit tests in `agent.rs` and `bootstrap.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
1. `ces_demo_gate_evicts_stale_tool_screenshot_only_when_enabled`:
   - Build a session with `view_image` tool result (containing an `Image`) followed by `edit` tool call + `is_error: false` result.
   - Run with `ces_demo_mode_gate: None` -> captured `ProviderRequest` still contains the `ContentBlock::Image`.
   - Run with `ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true))` -> captured `ProviderRequest` has the image replaced with `"Stale screenshot omitted"`, while `session` history still preserves the original `ContentBlock::Image`.
2. `ces_demo_gate_retries_dangling_promise_once_with_ephemeral_nudge`:
   - Mock provider returns `"The screenshot shows it is too dark. Let me fix the lighting."` (`EndTurn`, no tool calls) on attempt 1, then a `ToolUse` (or clean final summary) on attempt 2.
   - With gate on: asserts 2 provider requests were issued, request 2 ends with `DANGLING_PROMISE_NUDGE_TEXT`, and `Session` does NOT contain the nudge.
   - Also verify boundedness: if attempt 2 also returns a dangling promise, loop stops after 1 retry (2 total requests) and ends with `Done(EndTurn)`.
   - With gate off: asserts only 1 provider request is issued and `Done(EndTurn)` returns immediately.

In `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`:
3. `bootstrap_agent_config_wires_ces_demo_mode_gate_to_process_switch`:
   - Acquires `CES_DEMO_GATE_TEST_LOCK`, verifies `build_agent_config` reports `false` by default and flips live to `true` under `CesDemoGateGuard::enable()`.

- [ ] **Step 6: Run targeted tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_gate_)'
cargo nextest run --all-features -p yi-agent-runtime -E 'test(bootstrap_agent_config_wires_ces_demo_mode_gate)'
```
Expected: all PASS.

- [ ] **Step 7: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs
git commit -m "feat(core,runtime): gate stale screenshot eviction and dangling-promise retry on CES Demo"
```

---

### Task 5: Full Verification & CI

- [ ] **Step 1: Format and run `just ci-fast`**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: all checks green.

- [ ] **Step 2: Run full `just ci` before merging to `main`**

Run (from `yi-agent-rs/`):
```bash
just ci
```
Expected: all checks green (0 warnings, 0 test failures).
