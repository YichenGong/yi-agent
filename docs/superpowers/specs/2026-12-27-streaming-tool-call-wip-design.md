# Streaming Tool Call Work-In-Progress Indicator Design

## 1. Problem & Goal

When an agent invokes a tool with a large payload (most visibly `write`, as well as `edit` or long `bash` commands), the vast majority of wall-clock latency happens while the LLM streams the tool-call arguments JSON, not while the local tool executes on disk (which takes milliseconds).

Today the pipeline buffers silently during argument generation:
1. All three LLM stream parsers (`anthropic/stream.rs`, `openai/stream.rs`, `openai/responses/stream.rs`) already emit `ProviderEvent::ToolUseStart { id, name }` and `ProviderEvent::ToolUseDelta { id, partial_json }` incrementally.
2. `yi_agent_core::provider::accumulate_stream_guarded` swallows `ToolUseStart` internally without forwarding it to `on_event`.
3. `yi_agent_core::agent` only converts `ToolUseDelta` into `AgentEvent::DecodeDelta(partial_json)` for inference-speed telemetry; no tool-call lifecycle event is emitted until the entire assistant message finishes and JSON parsing succeeds (`AgentEvent::ToolCall { id, name, input }`).
4. As a result, `yi-agent-app-server`'s `Translator` emits `item/started` (`ToolStatus::Running`) only right before execution, and `write` completes milliseconds later with `item/completed`. The user stares at an empty transcript for 10+ seconds and then sees the completed card appear all at once.

**Goal:** Show a work-in-progress (`running`) tool-call card immediately when the model starts generating a tool call, extract and display its target summary (e.g., `path` for `write`/`edit`/`read`, `command` for `bash`) as soon as that field arrives in the stream, and display a live estimated **token count** (`generating_tokens`) in the collapsed card header until execution begins.

## 2. Non-Goals

- Streaming full file content inside the expanded card body.
- Changing persisted history format or completed `Item::ToolCall` JSON payloads.
- Changing tool execution semantics, permission approval timing, or live-preview snapshot hooks (`observe_preview_event` continues to run on `AgentEvent::ToolCall` when full `input` is ready).
- Redesigning the TUI (TUI only needs to stay exhaustive/compatible with the new `AgentEvent` variants).

## 3. Architecture & Data Flow

```
Provider SSE stream
  ├─ ToolUseStart { id, name }
  │    └─ accumulate_stream_guarded (after non-empty id/name check)
  │         └─ AgentEvent::ToolCallStart { id, name }
  │              └─ Translator::on_event
  │                   └─ Notification::ItemStarted {
  │                        id: item_id, call_id: id, name,
  │                        input: {}, status: Running,
  │                        generating_tokens: Some(0), ...
  │                      }
  │
  ├─ ToolUseDelta { id, partial_json }
  │    └─ agent.rs
  │         ├─ AgentEvent::DecodeDelta(partial_json)          [unchanged]
  │         └─ AgentEvent::ToolCallInputDelta { id, partial_json }
  │              └─ Translator::on_event
  │                   ├─ Incremental token counter (same ASCII/CJK ratio as token_estimate.rs)
  │                   ├─ Incremental top-level JSON string extractor (path/command/pattern/url/query)
  │                   └─ Throttled Notification::ItemStarted (reuses same item_id;
  │                        emits immediately when summary field first resolves,
  │                        then every >= 32 token increase)
  │
  └─ Full JSON parsed → tool execution starts
       └─ AgentEvent::ToolCall { id, name, input }            [unchanged]
            └─ Translator::on_event
                 └─ Reuses existing item_id for `id` (if present), updates `input` to full JSON,
                    clears `generating_tokens: None`, emits Notification::ItemStarted
                      └─ ToolResult / ToolExit / ToolTimeout
                           └─ Notification::ItemCompleted (generating_tokens: None)
```

### 3.1 `yi-agent-core`

1. **`provider.rs` (`accumulate_stream_guarded`)**:
   - In the `ProviderEvent::ToolUseStart { id, name }` arm, after validating `!id.is_empty() && !name.is_empty()` and inserting into `tool_uses`, call `on_event(ProviderEvent::ToolUseStart { id, name })`.
   - Empty `id` or empty `name` fragments continue to be ignored and NOT forwarded (preserving existing `ignores_tool_use_with_empty_name` and `ignores_tool_use_with_empty_id` tests).
   - Remove the stale comment in `agent.rs` that claimed `accumulate_stream_guarded` never forwards `ToolUseStart` (keep TTFT marking intact).

2. **`agent.rs` (`AgentEvent`)**:
   - Add two variants:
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
   - In `think_attempt` (`agent.rs`), forward:
     - `ProviderEvent::ToolUseStart { id, name }` → `tx.try_send(AgentEvent::ToolCallStart { id, name })`.
     - `ProviderEvent::ToolUseDelta { id, partial_json }` → emit `AgentEvent::ToolCallInputDelta { id, partial_json: partial_json.clone() }` AND keep `AgentEvent::DecodeDelta(partial_json)` unchanged.
   - Update exhaustive matches on `AgentEvent` in `yi-agent-core` (`managed_run.rs`), `yi-agent` (`tui/history.rs`, `tui/app/input_routing.rs`, `turn_log.rs`), etc. to handle the new variants cleanly (no-op where not needed).

3. **`token_estimate.rs`**:
   - Add a lightweight incremental struct `IncrementalTokenCounter`:
     ```rust
     #[derive(Debug, Clone, Default)]
     pub struct IncrementalTokenCounter {
         ascii_chars: usize,
         non_ascii_chars: usize,
     }

     impl IncrementalTokenCounter {
         pub fn push(&mut self, text: &str) { ... }
         pub fn tokens(&self) -> usize { ... }
     }
     ```
   - Uses the exact same `ASCII_CHARS_PER_TOKEN_NUM/DEN` (18/5) and `CJK_CHARS_PER_TOKEN_NUM/DEN` (13/10) integer formula as `estimate_text_tokens`, so incremental counts stay O(chunk_len) and consistent with the single source of truth.

### 3.2 `yi-agent-app-server`

1. **Wire Protocol (`protocol.rs`)**:
   - Add one optional field to `Item::ToolCall`:
     ```rust
     /// 模型正在流式生成该工具调用的入参时已累积的估算 token 数。
     ///
     /// 仅在流式生成阶段存在（`Some(n)`）；进入实际执行与终态时恒为 `None`，
     /// `skip_serializing_if = "Option::is_none"` 保证落盘历史与完成态 JSON 逐字节不变。
     #[serde(default, skip_serializing_if = "Option::is_none")]
     #[ts(optional)]
     generating_tokens: Option<u32>,
     ```
   - Regenerate TypeScript bindings via `cargo nextest run --all-features -p yi-agent-app-server export_bindings` so `desktop/src/lib/generated/Item.ts` includes `generating_tokens?: number`.

2. **Incremental Summary Field Extractor (`streaming_tool.rs` in `yi-agent-app-server`)**:
   - Extract a single target top-level string field from partial JSON without full JSON parsing, keyed by tool name (matching `desktop/src/lib/toolSummary.ts`):
     - `"read" | "write" | "edit" | "view_image" | "Skill"` → `"path"`
     - `"bash" | "process_start"` → `"command"`
     - `"grep" | "glob"` → `"pattern"`
     - `"web_fetch"` → `"url"`
     - `"web_search"` → `"query"`
     - Others → `None` (no summary field extraction needed; token progress still updates).
   - **Extraction algorithm** (pure function `extract_top_level_string_field(buf: &str, target_key: &str) -> Option<String>`):
     - Scans a JSON object at depth 1 (respecting string literals, backslash escapes, nested `{}`/`[]` skipped by tracking depth).
     - When it sees a complete key string at depth 1 matching `target_key`, followed by `:`, followed by a complete double-quoted JSON string value (closing unescaped `"`), it parses that single JSON string literal with `serde_json::from_str::<String>` (handling all Unicode/escape sequences accurately) and returns `Some(value)`.
     - If the string is still incomplete (closing quote not yet received), returns `None` and waits for more chunks.
     - Once extracted (`extracted_summary: bool`), stop scanning on subsequent deltas and stop buffering raw JSON bytes (memory stays O(1) even for 100 KB `write` payloads). Cap the pre-extraction buffer at 64 KiB so a huge non-target first field (e.g., if a model emits `content` before `path`) cannot grow unboundedly.

3. **`Translator` (`translate.rs`)**:
   - Extend `ToolItem` with streaming state:
     ```rust
     struct StreamingToolState {
         counter: yi_agent_core::token_estimate::IncrementalTokenCounter,
         last_emitted_tokens: u32,
         summary_key: Option<&'static str>,
         summary_extracted: bool,
         /// Bounded buffer used only until `summary_key` is extracted (max 64 KiB).
         prefix_buf: String,
     }
     ```
   - `STREAM_TOKEN_EMIT_STEP: u32 = 32` (emit updated `ItemStarted` whenever estimated tokens grow by at least 32 since last emission).
   - **`AgentEvent::ToolCallStart { id, name }`**:
     - `self.finalize_agent_msg(&mut out);`
     - Allocate `item_id`, insert `ToolItem` with `input: serde_json::json!({})`, `streaming: Some(StreamingToolState::new(&name))`.
     - Emit `Notification::ItemStarted` with `status: ToolStatus::Running`, `input: {}`, `generating_tokens: Some(0)`.
   - **`AgentEvent::ToolCallInputDelta { id, partial_json }`**:
     - Look up `ToolItem` by `id`. If missing or `streaming` is `None`, ignore.
     - `streaming.counter.push(&partial_json);`
     - Compute `tokens = streaming.counter.tokens().min(u32::MAX as usize) as u32`.
     - If `!streaming.summary_extracted` and `let Some(key) = streaming.summary_key`:
       - Append `partial_json` to `streaming.prefix_buf` (up to 64 KiB cap).
       - Call `extract_top_level_string_field(&streaming.prefix_buf, key)`.
       - If `Some(val)`: set `tool.input = serde_json::json!({ key: val })`, `streaming.summary_extracted = true`, `streaming.prefix_buf.clear()`, `streaming.prefix_buf.shrink_to_fit()`, and mark `emit_now = true`.
       - If `prefix_buf.len() >= 64 * 1024`: mark `summary_extracted = true` and clear buffer to prevent unbounded growth.
     - If `emit_now || tokens.saturating_sub(streaming.last_emitted_tokens) >= STREAM_TOKEN_EMIT_STEP`:
       - Update `streaming.last_emitted_tokens = tokens`.
       - Emit `Notification::ItemStarted` with the same `item_id`, current `tool.input`, `status: ToolStatus::Running`, `generating_tokens: Some(tokens)`.
   - **`AgentEvent::ToolCall { id, name, input }`**:
     - `self.finalize_agent_msg(&mut out);`
     - If `self.tool_items.get_mut(&id)` already exists (opened by `ToolCallStart`), **reuse its `item_id`**, replace `name` and `input`, set `streaming = None`, and emit `Notification::ItemStarted` with `generating_tokens: None`.
     - Otherwise (e.g., unit tests or paths that emit `ToolCall` directly without `ToolCallStart`), allocate a fresh `item_id` and emit `Notification::ItemStarted` with `generating_tokens: None` (100% backwards-compatible).
   - **Error / Retry / Cancellation cleanup**:
     - `ProviderRetry`: close any streaming-only tools (`streaming.is_some()`) with `ToolStatus::Failed` (or remove them? Marking `Failed` via `complete_tool` ensures the UI never leaves a dangling `running` card when a stream stalls mid-tool-call and retries). Note: `complete_tool` always sets `generating_tokens: None`.
     - `finish_turn` (`Done` / `Cancelled` / `Error`): existing `finalize_open_tools(ToolStatus::Failed, out)` already closes every open `tool_items` entry with `ItemCompleted` (`generating_tokens: None`), so cancelled/failed streams never leave stuck `running` cards.

### 3.3 Desktop UI (`desktop/src/`)

1. **`Session.apply` (`desktop/src/lib/session.ts`)**:
   - Already handles `item/started` by replacing an existing item in place when `item.id` matches (`const index = this.items.findIndex((i) => i.id === item.id)`). No change needed for in-place updates; add a unit test in `session.test.ts` verifying `item/started` updates an existing `toolCall`'s `input` and `generating_tokens` in place without duplicating it.

2. **`ToolCallCard.tsx`**:
   - In the collapsed header button:
     - Keep `[chevron] [ToolKindIcon] [item.name] [summary]`.
     - When `item.status === "running" && typeof item.generating_tokens === "number" && item.generating_tokens > 0`, render a subtle tabular-nums token badge next to the summary (before `StatusIndicator`):
       - Format: `t("tool.generatingTokens", { count: formatted })` (e.g. `420 tok` or `1.2k tok` using compact formatting for >= 1000, or plain locale/integer with `tok`). Let's keep it clean and exact: `{count} tok` for `< 1000` and `{n}k tok` (1 decimal) for `>= 1000`, e.g. `128 tok`, `1.4k tok`, with `tabular-nums` so width doesn't jitter.
     - Keep `StatusIndicator` on the right showing the existing spinning `执行中` / `Running`.
   - When `generating_tokens` becomes `undefined` (tool starts executing or completes), the badge disappears automatically.

3. **i18n (`zh/cards.ts`, `en/cards.ts`)**:
   - Add `"tool.generatingTokens": "{count} tok"` to both `zhCards` and `enCards`.

## 4. Edge Cases & Invariants

1. **Zero-argument tools**: `ToolUseStart` → `ToolUseEnd` without any `ToolUseDelta`. Card opens with `generating_tokens: Some(0)` (badge hidden at `0`, spinner visible), then `ToolCall` clears `generating_tokens` to `None`, then `ToolResult` completes it.
2. **Parallel tool calls in one assistant turn**: Each tool call has its own `call_id` and its own `ToolItem` + `StreamingToolState` in `Translator.tool_items`. Deltas route independently by `id`.
3. **Model outputs `content` before `path` in `write`**: The 64 KiB cap prevents unbounded buffering; the card still shows `write` + live `generating_tokens` spinner during generation, and gets the full `path` as soon as `ToolCall` arrives.
4. **Persisted history & replay**: `turn_driver.rs` only appends `Notification::ItemCompleted` to `completed_items`. `ItemCompleted` always has `generating_tokens: None`, which is omitted on serialization (`skip_serializing_if = "Option::is_none"`). Existing history files remain 100% compatible.
5. **Backwards compatibility**: Any caller/test sending `AgentEvent::ToolCall` without a preceding `ToolCallStart` behaves identically to before.

## 5. Verification Plan

- Rust unit tests:
  - `yi-agent-core`: `IncrementalTokenCounter` matches `estimate_text_tokens`; `accumulate_stream_guarded` forwards valid `ToolUseStart` and drops empty `id`/`name`.
  - `yi-agent-app-server`: `streaming_tool` extractor handles normal JSON, escaped quotes/backslashes/unicode, nested objects before target key, incomplete string values, and 64 KiB cap; `translate.rs` tests full streaming lifecycle (`ToolCallStart` → `ToolCallInputDelta` → `ToolCall` → `ToolResult`), throttling, `ProviderRetry` cleanup, and cancellation cleanup.
  - `bindings-check`: `cargo nextest run --all-features -p yi-agent-app-server export_bindings` updates `desktop/src/lib/generated/Item.ts`.
- Desktop tests:
  - `ToolCallCard.test.tsx`: shows `generating_tokens` badge + path while `running`, hides badge when `generating_tokens` is `0` or omitted or status is `completed`.
  - `session.test.ts`: in-place update of `toolCall` across multiple `item/started` notifications without duplication.
- Final CI gate: `just ci` green in worktree before merge.
