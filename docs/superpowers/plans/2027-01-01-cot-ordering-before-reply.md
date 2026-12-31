# CoT Ordering Before Reply Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix both root causes of CoT (`thinking`) appearing after assistant replies (`agentMessage`) — flushing OpenAI Chat reasoning blocks before text/tool deltas, and anchoring late-arriving `ThinkingBlock` items before the current step's outputs in both backend persistence and desktop live rendering.

**Architecture:** Three focused, independent changes with zero protocol or dependency additions: (1) `OpenaiParser::parse_frame` flushes `reasoning_buffer` before emitting `TextDelta` or `ToolUseStart`; (2) `turn_driver.rs` routes `ItemCompleted` writes through a pure `record_completed_item` helper that places a late `Item::Thinking` before trailing current-step `Item::AgentMessage` items without crossing prior `ToolCall`/`UserMessage`/`Interjection`/`Thinking` boundaries; (3) `desktop/src/lib/session.ts` tracks an `unclaimedReasoning` local block across current-step text/tool interruptions and, when no local block exists during live streaming, splices late `thinking` items before trailing current-step `agentMessage` / `running` `toolCall` items while leaving history replay untouched.

**Tech Stack:** Rust (`yi-agent-llm`, `yi-agent-app-server`, `cargo nextest`, `just`), TypeScript (`desktop`, `vitest`).

## Global Constraints

- Spec: `docs/superpowers/specs/2027-01-01-cot-ordering-before-reply-design.md`
- Zero new Cargo/npm dependencies, zero wire-protocol or `ThinkingToken` credential format changes.
- Do not migrate historical `threads.db` rows or reorder items during `Session` history replay (`replayIds !== null`).
- All Rust commands run under `yi-agent-rs/`; all frontend commands run under `desktop/`.
- Commit messages follow conventional commits (<= 72 chars first line), no `Co-Authored-By` trailers.

---

### Task 1: Flush OpenAI Chat `reasoning_buffer` before `TextDelta` and `ToolUseStart`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs:253-325`
- Test: `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs:798-850`

**Interfaces:**
- Consumes: `OpenaiParser::flush_reasoning_block(&mut self, events: &mut Vec<ProviderEvent>)` (existing at `openai/stream.rs:148`).
- Produces: `ProviderEvent::ThinkingBlock` emitted strictly before `ProviderEvent::TextDelta` and `ProviderEvent::ToolUseStart` for OpenAI Chat streams.

- [ ] **Step 1: Write failing tests in `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`**

In `mod tests` inside `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`, strengthen `reasoning_content_is_parsed_as_thinking_block` to assert `thinking_pos < text_pos`, and add three focused tests right below it:

```rust
    #[tokio::test]
    async fn thinking_block_is_flushed_before_text_delta_and_same_chunk_text() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan \"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"done\",\"content\":\"reply\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let last_reasoning_pos = events
            .iter()
            .rposition(|e| matches!(e, ProviderEvent::ReasoningDelta { .. }))
            .expect("ReasoningDelta must be present");
        let thinking_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ThinkingBlock { text, .. } if text == "plan done"))
            .expect("ThinkingBlock must be present");
        let text_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "reply"))
            .expect("TextDelta must be present");
        assert!(
            last_reasoning_pos < thinking_pos && thinking_pos < text_pos,
            "expected ReasoningDelta ({last_reasoning_pos}) < ThinkingBlock ({thinking_pos}) < TextDelta ({text_pos}): {events:?}"
        );
    }

    #[tokio::test]
    async fn thinking_block_is_flushed_before_tool_use_start() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"check file\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let thinking_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ThinkingBlock { text, .. } if text == "check file"))
            .expect("ThinkingBlock must be present");
        let tool_start_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ToolUseStart { id, name } if id == "call_1" && name == "read"))
            .expect("ToolUseStart must be present");
        assert!(
            thinking_pos < tool_start_pos,
            "expected ThinkingBlock ({thinking_pos}) < ToolUseStart ({tool_start_pos}): {events:?}"
        );
    }

    #[tokio::test]
    async fn reasoning_only_truncated_stream_still_flushes_thinking_block_before_stop() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"still thinking\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let thinking_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ThinkingBlock { text, .. } if text == "still thinking"))
            .expect("ThinkingBlock must be present");
        let stop_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::Stop { reason: StopReason::MaxTokens }))
            .expect("Stop(MaxTokens) must be present");
        assert!(thinking_pos < stop_pos);
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(thinking_block_is_flushed_before)'
```
Expected: FAIL because `ThinkingBlock` is emitted at `finish_reason`, after `TextDelta` and `ToolUseStart`.

- [ ] **Step 3: Implement early `flush_reasoning_block` in `OpenaiParser::parse_frame`**

In `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`, update lines 272–313:

```rust
                    if let Some(content) = delta.get("content").and_then(Value::as_str)
                        && !content.is_empty()
                    {
                        self.flush_reasoning_block(&mut events);
                        events.push(ProviderEvent::TextDelta(content.to_string()));
                    }

                    if let Some(tool_calls) = delta.get("tool_calls").and_then(|t| t.as_array())
                        && !tool_calls.is_empty()
                    {
                        self.flush_reasoning_block(&mut events);
                        for tc in tool_calls {
                            let index =
                                tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                            self.absorb_tool_call_delta(index, tc, &mut events);
                        }
                    }
```

And in the `"tool_calls"` arm of `finish_reason` (around line 306):

```rust
                        "tool_calls" => {
                            self.stopped = true;
                            self.flush_reasoning_block(&mut events);
                            self.finish_tool_calls(&mut events);
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::EndTurn,
                            });
                        }
```

- [ ] **Step 4: Run `yi-agent-llm` tests to verify all pass**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-llm
```
Expected: PASS (all existing and new tests in `yi-agent-llm` green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs
git commit -m "fix(llm): flush OpenAI chat thinking block before text and tool deltas"
```

---

### Task 2: Anchor late `Item::Thinking` before current-step `AgentMessage` in `turn_driver.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:850-856,1380-1385,1742-1747`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` (unit tests module at bottom of file)

**Interfaces:**
- Produces: `pub(crate) fn record_completed_item(completed_items: &mut Vec<crate::protocol::Item>, item: crate::protocol::Item)` in `turn_driver.rs`.
- Consumes: `crate::protocol::Item` enum (`Thinking`, `AgentMessage`, `ToolCall`, `Interjection`, `UserMessage`).

- [ ] **Step 1: Write failing unit tests for `record_completed_item`**

Add a `#[cfg(test)] mod thinking_order_tests` (or append to the existing `#[cfg(test)] mod tests` in `turn_driver.rs`):

```rust
#[cfg(test)]
mod thinking_order_tests {
    use super::record_completed_item;
    use crate::protocol::{Item, ToolStatus};

    fn agent_msg(id: &str, text: &str) -> Item {
        Item::AgentMessage {
            id: id.into(),
            text: text.into(),
        }
    }

    fn thinking(id: &str, text: &str) -> Item {
        Item::Thinking {
            id: id.into(),
            text: text.into(),
            redacted: false,
        }
    }

    fn tool_call(id: &str) -> Item {
        Item::ToolCall {
            id: id.into(),
            call_id: format!("call-{id}"),
            name: "read".into(),
            input: serde_json::json!({}),
            status: ToolStatus::Completed,
            result: Some("ok".into()),
            images: Vec::new(),
            truncated: false,
            generating_tokens: None,
        }
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items
            .iter()
            .map(|it| match it {
                Item::AgentMessage { id, .. }
                | Item::Thinking { id, .. }
                | Item::ToolCall { id, .. }
                | Item::UserInterjection { id, .. }
                | Item::UserMessage { id, .. } => id.as_str(),
            })
            .collect()
    }

    #[test]
    fn late_thinking_moves_before_current_step_agent_message() {
        let mut items = Vec::new();
        record_completed_item(&mut items, agent_msg("a1", "reading files"));
        record_completed_item(&mut items, thinking("th1", "plan"));
        record_completed_item(&mut items, tool_call("t1"));
        assert_eq!(ids(&items), vec!["th1", "a1", "t1"]);
    }

    #[test]
    fn late_thinking_does_not_cross_previous_step_tool_call() {
        let mut items = Vec::new();
        record_completed_item(&mut items, thinking("th1", "step 1"));
        record_completed_item(&mut items, agent_msg("a1", "calling read"));
        record_completed_item(&mut items, tool_call("t1"));
        record_completed_item(&mut items, agent_msg("a2", "calling grep"));
        record_completed_item(&mut items, thinking("th2", "step 2"));
        record_completed_item(&mut items, tool_call("t2"));
        assert_eq!(ids(&items), vec!["th1", "a1", "t1", "th2", "a2", "t2"]);
    }

    #[test]
    fn multiple_late_thinking_blocks_preserve_relative_order() {
        let mut items = Vec::new();
        record_completed_item(&mut items, thinking("th1a", "first"));
        record_completed_item(&mut items, agent_msg("a1", "reply"));
        record_completed_item(&mut items, thinking("th1b", "second"));
        assert_eq!(ids(&items), vec!["th1a", "th1b", "a1"]);
    }

    #[test]
    fn late_thinking_does_not_cross_interjection() {
        let mut items = Vec::new();
        record_completed_item(
            &mut items,
            Item::UserInterjection {
                id: "ij1".into(),
                text: "wait".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            },
        );
        record_completed_item(&mut items, agent_msg("a1", "sure"));
        record_completed_item(&mut items, thinking("th1", "adjusting"));
        assert_eq!(ids(&items), vec!["ij1", "th1", "a1"]);
    }
}
```

- [ ] **Step 2: Run test to verify it fails to compile**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thinking_order_tests)'
```
Expected: FAIL (`record_completed_item` not defined).

- [ ] **Step 3: Implement `record_completed_item` and wire all 3 `completed_items.push` sites**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`:
1. Add `record_completed_item`:

```rust
/// 将已完成的 item 记入本轮落盘列表。
///
/// 若 `item` 是 `Item::Thinking`，向前跳过末尾连续的 `Item::AgentMessage`
/// （这些是当前 LLM step 中因 `ToolCallStart` 提前落盘的过渡正文），将其插入
/// 它们之前；遇到任何非 `AgentMessage` 项（如前一步已完成的 `ToolCall`、
/// `UserMessage`、`Interjection` 或已有 `Thinking`）即停下，确保绝不跨 step。
pub(crate) fn record_completed_item(
    completed_items: &mut Vec<crate::protocol::Item>,
    item: crate::protocol::Item,
) {
    if matches!(item, crate::protocol::Item::Thinking { .. }) {
        let mut insert_at = completed_items.len();
        while insert_at > 0
            && matches!(
                completed_items[insert_at - 1],
                crate::protocol::Item::AgentMessage { .. }
            )
        {
            insert_at -= 1;
        }
        completed_items.insert(insert_at, item);
    } else {
        completed_items.push(item);
    }
}
```

2. Replace all 3 occurrences of `completed_items.push(item.clone());` (around lines 853, 1382, 1744) with `record_completed_item(&mut completed_items, item.clone());` (note: line 1382 has `completed_items` as `&mut Vec<Item>`, so pass `completed_items` directly without an extra `&mut` if it is already `&mut Vec<_>`).

- [ ] **Step 4: Run `yi-agent-app-server` tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thinking_order_tests)' && just test-crate yi-agent-app-server
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs
git commit -m "fix(app-server): anchor late thinking items before current-step agent messages"
```

---

### Task 3: Claim stashed local reasoning or anchor late `thinking` in desktop `Session`

**Files:**
- Modify: `desktop/src/lib/session.ts:245-251,425-432,745-750,1108-1262`
- Test: `desktop/src/lib/session.test.ts`

**Interfaces:**
- Internal state in `Session`:
  - `private unclaimedReasoning: ReasoningItem | null = null;`
  - `private stashReasoningRun(): void`
  - `private insertLateThinkingBeforeCurrentStep(item: Item): void`
- Public behavior: `Session.apply(notification)` preserves CoT-before-reply ordering during live turns (`replayIds === null`) without changing replay ordering (`replayIds !== null`).

- [ ] **Step 1: Write failing tests in `desktop/src/lib/session.test.ts`**

Append a `describe("late thinking ordering", ...)` block to `desktop/src/lib/session.test.ts`:

```ts
describe("late thinking ordering", () => {
  it("claims stashed local reasoning block when server thinking arrives after agentMessage", () => {
    const s = new Session();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "hi" } },
    });
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "thinking...", kind: "content" },
    });
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({
      method: "item/delta",
      params: { thread_id: "t", item_id: "a1", delta: "answer" },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "thinking...", redacted: false },
      },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "thinking...", redacted: false },
      },
    });

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "thinking:th1",
      "agentMessage:a1",
    ]);
  });

  it("places late thinking without deltas before current-step agentMessage and running toolCall", () => {
    const s = new Session();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "check" } },
    });
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({
      method: "item/delta",
      params: { thread_id: "t", item_id: "a1", delta: "reading..." },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "reading..." } },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "toolCall", id: "tc1", call_id: "c1", name: "read", input: {}, status: "running" },
      },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "plan", redacted: false },
      },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "plan", redacted: false },
      },
    });

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "thinking:th1",
      "agentMessage:a1",
      "toolCall:tc1",
    ]);
  });

  it("does not move step-2 late thinking across step-1 completed toolCall", () => {
    const s = new Session();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "multi" } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "thinking", id: "th1", text: "s1", redacted: false } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "step 1" } },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "tc1",
          call_id: "c1",
          name: "read",
          input: {},
          status: "completed",
          result: "ok",
        },
      },
    });
    // Step 2: agentMessage + running toolCall arrive before thinking
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a2", text: "step 2" } },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "toolCall", id: "tc2", call_id: "c2", name: "grep", input: {}, status: "running" },
      },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "thinking", id: "th2", text: "s2", redacted: false } },
    });

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "thinking:th1",
      "agentMessage:a1",
      "toolCall:tc1",
      "thinking:th2",
      "agentMessage:a2",
      "toolCall:tc2",
    ]);
  });

  it("preserves server order during history replay", () => {
    const s = new Session();
    s.beginReplay();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "old" } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "reply" } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "thinking", id: "th1", text: "old cot", redacted: false } },
    });
    s.endReplay();

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "agentMessage:a1",
      "thinking:th1",
    ]);
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/lib/session.test.ts -t "late thinking ordering"
```
Expected: FAIL on the first three tests (thinking lands after `agentMessage`/`toolCall` or duplicates the local reasoning block).

- [ ] **Step 3: Implement `unclaimedReasoning`, `stashReasoningRun`, and `insertLateThinkingBeforeCurrentStep` in `desktop/src/lib/session.ts`**

1. Add field next to `openReasoning` (around line 245):
```ts
  private unclaimedReasoning: ReasoningItem | null = null;
```
2. Clear `this.unclaimedReasoning = null` in `adoptEpoch` (alongside `this.openReasoning = null`) and in `breakReasoningRun()`:
```ts
  private breakReasoningRun(): void {
    this.openReasoning = null;
    this.unclaimedReasoning = null;
  }

  /**
   * 当前 step 的助手输出（agentMessage / running toolCall）到来时断开实时推理流，
   * 但把未接管的本地块暂存到 `unclaimedReasoning`，以便同一 step 晚到的服务端
   * `thinking` 项能就地认领，避免回复前后各出现一块。
   */
  private stashReasoningRun(): void {
    if (this.openReasoning !== null) {
      this.unclaimedReasoning = this.openReasoning;
      this.openReasoning = null;
    }
  }

  private insertLateThinkingBeforeCurrentStep(item: Item): void {
    let insertAt = this.items.length;
    while (insertAt > 0) {
      const prev = this.items[insertAt - 1];
      if (
        prev.type === "agentMessage" ||
        (prev.type === "toolCall" && prev.status === "running")
      ) {
        insertAt -= 1;
      } else {
        break;
      }
    }
    if (insertAt < this.items.length) {
      this.items.splice(insertAt, 0, item);
      this.structuralVersion += 1;
    } else {
      this.insertAfterLastServerItem(item);
    }
  }
```
3. In `Session.apply`:
   - In `case "item/started"` / `case "item/completed"`:
     - Keep the existing `item.type === "thinking" && this.openReasoning && index < 0` takeover branch.
     - Right after it, if `item.type === "thinking" && this.replayIds === null && this.unclaimedReasoning && this.items.findIndex((i) => i.id === item.id) < 0`:
       ```ts
       const held = this.items.findIndex((i) => i.id === this.unclaimedReasoning!.id);
       this.unclaimedReasoning = null;
       if (held >= 0) {
         this.items[held] = Session.mergeThinkingText(this.items[held], item);
         this.structuralVersion += 1;
         this.lastServerItemId = item.id;
         break;
       }
       ```
     - Replace the unconditional `this.breakReasoningRun();` (around line 1144) with:
       ```ts
       if (
         item.type === "agentMessage" ||
         (item.type === "toolCall" && item.status === "running")
       ) {
         this.stashReasoningRun();
       } else {
         this.breakReasoningRun();
       }
       ```
     - Note: `insertAfterLastServerItem(item)` internally calls `this.breakReasoningRun()` at line 723! For `agentMessage` we must NOT lose `unclaimedReasoning` when `insertAfterLastServerItem` inserts the first `agentMessage` of the step. Change `insertAfterLastServerItem` to call `this.stashReasoningRun()` instead of `this.breakReasoningRun()` when `item.type === "agentMessage"`, or call `this.breakReasoningRun()` only for non-`agentMessage` items inside `insertAfterLastServerItem`:
       ```ts
       if (item.type === "agentMessage") {
         this.stashReasoningRun();
       } else {
         this.breakReasoningRun();
       }
       ```
     - In the `else if (item.type === "thinking")` branch (around line 1163):
       ```ts
       } else if (item.type === "thinking") {
         if (this.replayIds === null) {
           this.insertLateThinkingBeforeCurrentStep(item);
         } else {
           this.insertAfterLastServerItem(item);
         }
       }
       ```
   - In `case "item/delta"` (around line 1197): replace `this.breakReasoningRun();` with `this.stashReasoningRun();`.
   - In `case "thread/reasoningDelta"` when creating a new local `ReasoningItem` (`else` branch around line 1240): set `this.unclaimedReasoning = null;` before creating the new block.

- [ ] **Step 4: Run desktop unit tests to verify all pass**

Run:
```bash
cd desktop && npx vitest run src/lib/session.test.ts
```
Expected: PASS (all existing and new tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/session.test.ts
git commit -m "fix(desktop): claim stashed reasoning or anchor late thinking before step outputs"
```

---

### Task 4: Full Verification

**Files:**
- Verify only (no code edits unless fmt/clippy flags an issue)

**Interfaces:**
- Consumes: Tasks 1–3 commits.

- [ ] **Step 1: Run Rust formatting and fast CI gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: PASS with zero formatting, clippy, test, or secret-check issues.

- [ ] **Step 2: Run desktop test suite**

Run:
```bash
cd desktop && npm test
```
Expected: PASS.
