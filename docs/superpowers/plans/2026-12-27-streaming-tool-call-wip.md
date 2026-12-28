# Streaming Tool Call Work-In-Progress Indicator Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show a work-in-progress (`running`) tool-call card as soon as the LLM starts streaming a tool call, with live target summary extraction (e.g. `path` for `write`) and live estimated token count (`generating_tokens`) in the collapsed card header.

**Architecture:** Forward `ProviderEvent::ToolUseStart` through `accumulate_stream_guarded` into two new `AgentEvent` variants (`ToolCallStart`, `ToolCallInputDelta`) in `yi-agent-core`. In `yi-agent-app-server`, add an optional `generating_tokens: Option<u32>` field to `Item::ToolCall`, incrementally count tokens and extract the top-level summary string field in `Translator`, and emit throttled `item/started` updates reusing the same `item_id` when `AgentEvent::ToolCall` arrives. Render the live token badge in `desktop/src/components/ToolCallCard.tsx`.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-app-server`, `yi-agent`, `ts-rs`), TypeScript / React / Vitest (`desktop/`).

## Global Constraints

- Never modify or commit directly on `main`; work inside a dedicated git worktree.
- Completed `Item::ToolCall` JSON payloads and persisted history must remain byte-identical (`generating_tokens: None` with `skip_serializing_if = "Option::is_none"`).
- `AgentEvent::DecodeDelta` and `AgentEvent::ToolCall` semantics must remain unchanged so inference telemetry, permission approval, and live-preview hooks have zero regressions.
- Progress display uses estimated **token count** (not byte count), using the same ASCII/CJK ratio as `yi_agent_core::token_estimate`.
- Re-export TypeScript bindings via `cargo nextest run --all-features -p yi-agent-app-server export_bindings` whenever `protocol.rs` changes.
- Before final completion, run `cargo fmt --all` and `just ci` in `yi-agent-rs/` and `npm test` in `desktop/`.

---

### Task 1: Add `IncrementalTokenCounter` and forward `ToolUseStart` + `ToolCallInputDelta` in `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/managed_run.rs` (only if exhaustive match requires it)

**Interfaces:**
- Produces:
  - `yi_agent_core::token_estimate::IncrementalTokenCounter { push(&mut self, text: &str), tokens(&self) -> usize }`
  - `yi_agent_core::AgentEvent::ToolCallStart { id: String, name: String }`
  - `yi_agent_core::AgentEvent::ToolCallInputDelta { id: String, partial_json: String }`

- [ ] **Step 1: Write failing tests for `IncrementalTokenCounter` and `ToolUseStart` forwarding**

In `yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs` (`#[cfg(test)] mod tests`), add:
```rust
#[test]
fn incremental_counter_matches_estimate_text_tokens_across_chunks() {
    let full = r#"{"path":"src/main.rs","content":"你好世界\nfn main() { println!(\"ok\"); }"}"#;
    let mut counter = IncrementalTokenCounter::default();
    for chunk in full.as_bytes().chunks(7) {
        // split safely on char boundaries
        let _ = chunk;
    }
    let chunks = [
        r#"{"path":"src/"#,
        r#"main.rs","content":""#,
        "你好",
        "世界\\nfn main() ",
        r#"{ println!(\"ok\"); }"}"#,
    ];
    for c in chunks {
        counter.push(c);
    }
    assert_eq!(counter.tokens(), estimate_text_tokens(&chunks.concat()));
}
```

In `yi-agent-rs/crates/yi-agent-core/src/provider.rs` (`#[cfg(test)] mod tests`), add:
```rust
#[tokio::test]
async fn accumulate_stream_forwards_valid_tool_use_start_via_callback() {
    let events = vec![
        ProviderEvent::ToolUseStart {
            id: "t1".into(),
            name: "write".into(),
        },
        ProviderEvent::ToolUseDelta {
            id: "t1".into(),
            partial_json: r#"{"path":"a.txt"}"#.into(),
        },
        ProviderEvent::ToolUseEnd { id: "t1".into() },
        ProviderEvent::Stop {
            reason: StopReason::EndTurn,
        },
    ];
    let mut seen = Vec::new();
    let (content, _, _) = accumulate_stream(
        futures::stream::iter(events).boxed(),
        |ev| seen.push(ev),
        None,
    )
    .await
    .unwrap();
    assert_eq!(content.len(), 1);
    assert!(seen.iter().any(|e| matches!(
        e,
        ProviderEvent::ToolUseStart { id, name } if id == "t1" && name == "write"
    )));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(incremental_counter_matches_estimate_text_tokens_across_chunks) | test(accumulate_stream_forwards_valid_tool_use_start_via_callback)'
```
Expected: FAIL (`IncrementalTokenCounter` not found / `ToolUseStart` not forwarded).

- [ ] **Step 3: Implement `IncrementalTokenCounter`, `ToolUseStart` forwarding, and `AgentEvent` variants**

In `yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs`, add:
```rust
/// O(chunk_len) 增量 token 计数器，使用与 [`estimate_text_tokens`] 完全相同的比率。
#[derive(Debug, Clone, Default)]
pub struct IncrementalTokenCounter {
    ascii_chars: usize,
    non_ascii_chars: usize,
}

impl IncrementalTokenCounter {
    pub fn push(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_ascii() {
                self.ascii_chars += 1;
            } else {
                self.non_ascii_chars += 1;
            }
        }
    }

    pub fn tokens(&self) -> usize {
        (self.ascii_chars * ASCII_CHARS_PER_TOKEN_DEN).div_ceil(ASCII_CHARS_PER_TOKEN_NUM)
            + (self.non_ascii_chars * CJK_CHARS_PER_TOKEN_DEN).div_ceil(CJK_CHARS_PER_TOKEN_NUM)
    }
}
```

In `yi-agent-rs/crates/yi-agent-core/src/provider.rs` (`accumulate_stream_guarded`, around line 393):
```rust
tool_uses.insert(id.clone(), (name.clone(), String::new()));
on_event(ProviderEvent::ToolUseStart { id, name });
```

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
1. Add to `pub enum AgentEvent`:
```rust
    /// Model started streaming a tool call header (before arguments finish).
    ToolCallStart {
        id: String,
        name: String,
    },
    /// Incremental JSON argument chunk for an in-flight streaming tool call.
    ToolCallInputDelta {
        id: String,
        partial_json: String,
    },
```
2. In the `accumulate_stream_guarded` callback (around line 3743):
```rust
            ProviderEvent::ToolUseStart { id, name } => {
                mark_first_token(&first_token_at, true);
                let _ = tx.try_send(AgentEvent::ToolCallStart { id, name });
            }
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                mark_first_token(&first_token_at, !partial_json.is_empty());
                let _ = tx.try_send(AgentEvent::ToolCallInputDelta {
                    id,
                    partial_json: partial_json.clone(),
                });
                let _ = tx.try_send(AgentEvent::DecodeDelta(partial_json));
            }
```
3. Update any exhaustive `match` on `AgentEvent` in `yi-agent-core` (e.g., `managed_run.rs`) to ignore `ToolCallStart { .. } | ToolCallInputDelta { .. }`.

- [ ] **Step 4: Run `yi-agent-core` tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-core
```
Expected: PASS (including existing `ignores_tool_use_with_empty_name`, `ignores_tool_use_with_empty_id`, and `tool_use_start_marks_first_token_before_buffered_arguments_arrive`).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs yi-agent-rs/crates/yi-agent-core/src/provider.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/managed_run.rs
git commit -m "feat(core): emit ToolCallStart and ToolCallInputDelta during streaming"
```

---

### Task 2: Add streaming JSON summary extractor module in `yi-agent-app-server`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/streaming_tool.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` (declare `mod streaming_tool;`)

**Interfaces:**
- Consumes: `yi_agent_core::token_estimate::IncrementalTokenCounter`
- Produces:
  - `pub(crate) fn summary_key_for_tool(name: &str) -> Option<&'static str>`
  - `pub(crate) fn extract_top_level_string_field(buf: &str, target_key: &str) -> Option<String>`
  - `pub(crate) struct StreamingToolState` with `new(tool_name: &str) -> Self`, `push_delta(&mut self, partial_json: &str) -> StreamingUpdate` where `StreamingUpdate { tokens: u32, extracted_summary: Option<(&'static str, String)>, should_emit: bool }`

- [ ] **Step 1: Write `streaming_tool.rs` with unit tests first (TDD)**

Create `yi-agent-rs/crates/yi-agent-app-server/src/streaming_tool.rs` implementing:
- `summary_key_for_tool(name: &str) -> Option<&'static str>`:
  - `"read" | "write" | "edit" | "view_image" | "Skill"` => `Some("path")`
  - `"bash" | "process_start"` => `Some("command")`
  - `"grep" | "glob"` => `Some("pattern")`
  - `"web_fetch"` => `Some("url")`
  - `"web_search"` => `Some("query")`
  - `_` => `None`
- `extract_top_level_string_field(buf: &str, target_key: &str) -> Option<String>`:
  - Byte-oriented scanner over `buf`: skips leading whitespace, expects `{`, iterates top-level key/value pairs at depth 1.
  - Parses key string literal (respecting `\"` and `\\`). If the closing quote is not yet in `buf`, returns `None`.
  - Skips whitespace and `:`, skips whitespace.
  - If key matches `target_key` and next byte is `"`: finds closing unescaped `"`, decodes with `serde_json::from_str::<String>(&buf[start..=end]).ok()`, and returns it.
  - Otherwise skips the value cleanly:
    - If `"`: scans to closing unescaped `"` (if incomplete, returns `None`).
    - If `{` or `[`: scans nested brackets while respecting strings/escapes until depth returns to 0 (if incomplete, returns `None`).
    - Otherwise scans primitive token until `,` or `}` (if neither found yet, returns `None`).
  - Skips `,` and continues to next pair.
- `StreamingToolState`:
  - `STREAM_TOKEN_EMIT_STEP: u32 = 32`
  - `MAX_PREFIX_BUF_BYTES: usize = 64 * 1024`
  - Tracks `counter: IncrementalTokenCounter`, `last_emitted_tokens: u32`, `summary_key: Option<&'static str>`, `summary_extracted: bool`, `prefix_buf: String`.
  - `push_delta(&mut self, partial_json: &str) -> StreamingUpdate`:
    - Pushes into `counter`, computes `tokens`.
    - If `!summary_extracted` and `let Some(key) = summary_key`: appends to `prefix_buf` (capped at `MAX_PREFIX_BUF_BYTES`), calls `extract_top_level_string_field`. On `Some(val)`, sets `summary_extracted = true`, clears & shrinks `prefix_buf`, sets `extracted_summary = Some((key, val))`. If `prefix_buf.len() >= MAX_PREFIX_BUF_BYTES`, sets `summary_extracted = true` and clears & shrinks `prefix_buf`.
    - `should_emit = extracted_summary.is_some() || tokens.saturating_sub(self.last_emitted_tokens) >= STREAM_TOKEN_EMIT_STEP`.
    - If `should_emit`, updates `self.last_emitted_tokens = tokens`.

Unit tests in `streaming_tool.rs`:
1. `extracts_path_once_closing_quote_arrives`: partial `{"path":"src/a` returns `None`; after `.rs","content":"...` returns `Some("src/a.rs")`.
2. `handles_escaped_quotes_and_unicode_in_command`: `{"command":"echo \"hello\\n世界\""}` returns `Some("echo \"hello\n世界\"")`.
3. `skips_earlier_nested_object_before_target_key`: `{"meta":{"path":"wrong"},"path":"right.rs"}` returns `Some("right.rs")`.
4. `caps_prefix_buffer_when_large_field_precedes_path`: feeding >64 KiB of `"content"` before `"path"` stops buffering and keeps `prefix_buf` empty without panicking.
5. `throttles_emissions_to_32_token_steps_but_emits_immediately_on_summary`: verifies `should_emit` fires immediately on summary extraction and then only every >= 32 tokens.

- [ ] **Step 2: Wire module in `lib.rs` and run tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(streaming_tool::)'
```
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/streaming_tool.rs yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): add streaming tool summary extractor and token counter"
```

---

### Task 3: Add `generating_tokens` to protocol and wire `Translator` + workspace callers

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: all `Item::ToolCall { ... }` struct literals in `yi-agent-app-server` and `yi-agent` (add `generating_tokens: None`)
- Modify: exhaustive `AgentEvent` matches in `yi-agent` (`tui/history.rs`, `tui/app/input_routing.rs`, `turn_log.rs`, `main.rs` if any)
- Regenerate: `desktop/src/lib/generated/Item.ts`

**Interfaces:**
- Consumes: `AgentEvent::ToolCallStart`, `AgentEvent::ToolCallInputDelta`, `streaming_tool::StreamingToolState`
- Produces:
  - `Item::ToolCall { ..., generating_tokens: Option<u32> }`
  - `desktop/src/lib/generated/Item.ts` with `generating_tokens?: number`

- [ ] **Step 1: Add failing tests in `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`**

Add tests covering:
1. `tool_call_start_and_deltas_emit_in_progress_path_and_tokens_then_reuse_item_id`:
   - Feed `AgentEvent::ToolCallStart { id: "c1", name: "write" }` → asserts 1 `ItemStarted` with `status: Running`, `input: {}`, `generating_tokens: Some(0)`, records `item_id`.
   - Feed `ToolCallInputDelta` chunks containing `"path":"src/foo.rs"` → asserts `ItemStarted` with **same `item_id`**, `input == {"path": "src/foo.rs"}`, `generating_tokens: Some(n)`.
   - Feed large `ToolCallInputDelta` chunk (>32 tokens) → asserts `ItemStarted` with **same `item_id`**, larger `generating_tokens`.
   - Feed `AgentEvent::ToolCall { id: "c1", name: "write", input: {"path": "src/foo.rs", "content": "..."} }` → asserts `ItemStarted` with **same `item_id`**, full `input`, `generating_tokens: None`.
   - Feed `AgentEvent::ToolResult { id: "c1", result: ToolResult::text("ok") }` → asserts `ItemCompleted` with **same `item_id`**, `status: Completed`, `generating_tokens: None`, and serialized JSON does NOT contain `"generating_tokens"`.
2. `provider_retry_closes_streaming_only_tool_items_as_failed`:
   - Feed `ToolCallStart { id: "c1", name: "write" }`, then `ProviderRetry { ... }` → asserts `ItemCompleted` with `status: Failed` and `generating_tokens: None` is emitted before/with `TurnRetry`, and `tool_items` no longer contains `"c1"`.
3. `cancelled_turn_mid_tool_stream_closes_open_tool_as_failed`:
   - Feed `ToolCallStart { id: "c1", name: "write" }`, then `Cancelled` → asserts `ItemCompleted` with `status: Failed` and `generating_tokens: None`.

- [ ] **Step 2: Update `protocol.rs`, `translate.rs`, and struct literals across workspace**

1. In `protocol.rs`, add `generating_tokens` to `Item::ToolCall`:
```rust
        /// 模型正在流式生成该工具调用的入参时已累积的估算 token 数。
        ///
        /// 仅在流式生成阶段存在（`Some(n)`）；进入实际执行与终态时恒为 `None`，
        /// `skip_serializing_if = "Option::is_none"` 保证落盘历史与完成态 JSON 逐字节不变。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        generating_tokens: Option<u32>,
```
2. In `translate.rs`:
   - Add `streaming: Option<crate::streaming_tool::StreamingToolState>` to `ToolItem`.
   - Handle `AgentEvent::ToolCallStart { id, name }`: finalize open agent msg, allocate `item_id`, insert `ToolItem` with `input: serde_json::json!({})` and `streaming: Some(StreamingToolState::new(&name))`, emit `Notification::ItemStarted` with `generating_tokens: Some(0)`.
   - Handle `AgentEvent::ToolCallInputDelta { id, partial_json }`: update `tool.streaming`; if `extracted_summary` is `Some((k, v))`, set `tool.input = serde_json::json!({ k: v })`; if `update.should_emit`, emit `Notification::ItemStarted` with `generating_tokens: Some(update.tokens)`.
   - Update `AgentEvent::ToolCall { id, name, input }`: if `self.tool_items.get_mut(&id)` exists, reuse its `item_id`, update `name`, `input`, clear `streaming = None`; else allocate a new `item_id`. Emit `Notification::ItemStarted` with `generating_tokens: None`.
   - In `AgentEvent::ProviderRetry { .. }`: collect `call_id`s whose `streaming.is_some()` and close each via `self.complete_tool(&call_id, ToolStatus::Failed, None, Vec::new(), &mut out)` before pushing `TurnRetry`.
   - In `complete_tool`: emit `Item::ToolCall { ..., generating_tokens: None }`.
3. Add `generating_tokens: None` to all other `Item::ToolCall { ... }` constructions in `yi-agent-app-server` and `yi-agent`, and add `AgentEvent::ToolCallStart { .. } | AgentEvent::ToolCallInputDelta { .. } => {}` to exhaustive matches in `yi-agent`.

- [ ] **Step 3: Regenerate TS bindings and run Rust tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server export_bindings
just test-crate yi-agent-app-server
just test-crate yi-agent
```
Expected: PASS, and `desktop/src/lib/generated/Item.ts` now contains `generating_tokens?: number`.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/ desktop/src/lib/generated/Item.ts
git commit -m "feat(app-server): stream tool call progress with path and token count"
```

---

### Task 4: Render live `generating_tokens` in Desktop `ToolCallCard` and verify `Session` in-place updates

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/cards.ts`
- Modify: `desktop/src/lib/i18n/messages/en/cards.ts`
- Modify: `desktop/src/components/ToolCallCard.tsx`
- Modify: `desktop/src/components/ToolCallCard.test.tsx`
- Modify: `desktop/src/lib/session.test.ts`

**Interfaces:**
- Consumes: `Item.generating_tokens?: number` from `desktop/src/lib/generated/Item.ts`
- Produces: collapsed header token progress indicator in `ToolCallCard`

- [ ] **Step 1: Write failing tests in `ToolCallCard.test.tsx` and `session.test.ts`**

In `desktop/src/components/ToolCallCard.test.tsx`, add:
```tsx
  it("shows live generating token count while running and hides it when 0 or completed", () => {
    const { rerender } = render(
      <ToolCallCard
        item={bash({ path: "src/app.rs" }, { name: "write", status: "running", generating_tokens: 420 })}
      />,
    );
    expect(screen.getByText("src/app.rs")).toBeTruthy();
    expect(screen.getByText("420 tok")).toBeTruthy();

    rerender(
      <ToolCallCard
        item={bash({ path: "src/app.rs" }, { name: "write", status: "running", generating_tokens: 1450 })}
      />,
    );
    expect(screen.getByText("1.5k tok")).toBeTruthy();

    rerender(
      <ToolCallCard
        item={bash({ path: "src/app.rs" }, { name: "write", status: "running", generating_tokens: 0 })}
      />,
    );
    expect(screen.queryByText(/tok$/)).toBeNull();

    rerender(
      <ToolCallCard
        item={bash({ path: "src/app.rs" }, { name: "write", status: "completed", generating_tokens: 420 })}
      />,
    );
    expect(screen.queryByText(/tok$/)).toBeNull();
  });
```

In `desktop/src/lib/session.test.ts`, add a test verifying that sequential `item/started` notifications with the same `item.id` (streaming start → path+tokens update → full input execution → `item/completed`) update the `toolCall` item in place without creating duplicates.

- [ ] **Step 2: Run desktop tests to verify they fail**

Run (from `desktop/`):
```bash
npx vitest run src/components/ToolCallCard.test.tsx src/lib/session.test.ts
```
Expected: `ToolCallCard.test.tsx` FAILS (`420 tok` not rendered).

- [ ] **Step 3: Implement i18n keys and `ToolCallCard` token badge**

In `desktop/src/lib/i18n/messages/zh/cards.ts` and `desktop/src/lib/i18n/messages/en/cards.ts`, add:
```ts
  "tool.generatingTokens": "{count} tok",
```

In `desktop/src/components/ToolCallCard.tsx`:
Add helper:
```ts
function formatGeneratingTokens(tokens: number): string {
  if (tokens >= 1000) {
    return `${(tokens / 1000).toFixed(1)}k`;
  }
  return String(tokens);
}
```
In the collapsed header button (between `{summary && ...}` and `<StatusIndicator status={item.status} />`):
```tsx
        {item.status === "running" &&
          typeof item.generating_tokens === "number" &&
          item.generating_tokens > 0 && (
            <span
              data-testid="tool-generating-tokens"
              className="shrink-0 font-mono text-fg-subtle tabular-nums"
            >
              {t("tool.generatingTokens", {
                count: formatGeneratingTokens(item.generating_tokens),
              })}
            </span>
          )}
```

- [ ] **Step 4: Run desktop tests and typecheck**

Run (from `desktop/`):
```bash
npx vitest run src/components/ToolCallCard.test.tsx src/lib/session.test.ts
npm run build
```
Expected: PASS and clean TypeScript build.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/cards.ts desktop/src/lib/i18n/messages/en/cards.ts desktop/src/components/ToolCallCard.tsx desktop/src/components/ToolCallCard.test.tsx desktop/src/lib/session.test.ts
git commit -m "feat(desktop): show live token count on streaming tool call cards"
```

---

### Task 5: Full verification

- [ ] **Step 1: Run formatting and Rust CI gate**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all
just ci
```
Expected: All gates green (including `bindings-diff-check`, clippy, nextest).

- [ ] **Step 2: Run full desktop test suite**

Run (from `desktop/`):
```bash
npm test
```
Expected: All tests pass.
