# OpenAI Chat ThinkingBlock Before Stop Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Emit `ProviderEvent::ThinkingBlock` before `ProviderEvent::Stop` in `OpenaiParser` so `guard_terminal` preserves both `ThinkingBlock` and any trailing `Usage` chunk in OpenAI Chat streams.

**Architecture:** Add a `flush_reasoning_block` helper on `OpenaiParser` in `yi-agent-llm/src/openai/stream.rs` and call it before pushing `ProviderEvent::Stop` across all termination paths (`finish_reason` and `[DONE]`). Keep `guard_terminal` strict (latching on `Stop`, allowing only trailing `Usage`) and add `OpenaiStream` + `guard_terminal` integration tests in `yi-agent-llm/src/openai/client.rs`.

**Tech Stack:** Rust (`yi-agent-llm`, `yi-agent-core`, `futures`, `tokio`), `cargo nextest`, `just ci-fast`, `just ci`.

## Global Constraints

- Do NOT relax `guard_terminal` to accept arbitrary content blocks after `Stop`; fix the event emission order at the source (`OpenaiParser`).
- `ThinkingBlock` must be emitted at most once per response (`std::mem::take(&mut self.reasoning_buffer)`).
- Do NOT alter `OpenaiRequest::from` `reasoning_content` serialization rules or Anthropic / Responses parsers.
- Update `docs/project-management/yi-agent-llm.md` with verifiable criteria in the same branch.

---

### Task 1: Add Failing Ordering & `guard_terminal` Integration Tests, Then Fix `OpenaiParser`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs:144-162, 277-322, 793-826`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs:454-464`
- Modify: `docs/project-management/yi-agent-llm.md`

**Interfaces:**
- Consumes: `OpenaiStream::new`, `guard_terminal`, `ProviderEvent::{ThinkingBlock, Stop, Usage, ToolUseEnd}`.
- Produces: invariant that `OpenaiParser` always emits `ThinkingBlock` strictly before `Stop`.

- [ ] **Step 1: Add ordering assertion in `stream.rs` and `guard_terminal` integration tests in `client.rs`**

In `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`, at the end of `reasoning_content_is_parsed_as_thinking_block` (around line 825), append:

```rust
        let thinking_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ThinkingBlock { .. }))
            .expect("ThinkingBlock must be present");
        let stop_pos = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::Stop { .. }))
            .expect("Stop must be present");
        assert!(
            thinking_pos < stop_pos,
            "ThinkingBlock (idx {thinking_pos}) must be emitted before Stop (idx {stop_pos})"
        );
```

In `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs`, inside `mod tests` (lines 455–464), add:

```rust
    use super::guard_terminal;
    use crate::openai::stream::OpenaiStream;
    use bytes::Bytes;
    use futures::StreamExt;
    use yi_agent_core::{ProviderEvent, StopReason, ThinkingToken};

    async fn collect_guarded(body: &'static str) -> Vec<ProviderEvent> {
        let byte_stream =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from_static(body.as_bytes()))]);
        let event_stream = OpenaiStream::new(byte_stream)
            .map(|item| item.unwrap_or_else(ProviderEvent::StreamError))
            .boxed();
        guard_terminal(event_stream).collect().await
    }

    #[tokio::test]
    async fn guard_terminal_preserves_thinking_block_and_trailing_usage_on_stop() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"deep\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n\
             data: [DONE]\n\n";
        let events = collect_guarded(body).await;

        let thinking = events.iter().find_map(|e| match e {
            ProviderEvent::ThinkingBlock { text, token } => Some((text.as_str(), token)),
            _ => None,
        });
        assert_eq!(thinking, Some(("think deep", &ThinkingToken::None)));
        assert!(events.iter().any(|e| matches!(
            e,
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        )));
        assert!(
            events.iter().any(|e| matches!(
                e,
                ProviderEvent::Usage(u) if u.input_tokens == 10 && u.output_tokens == 5
            )),
            "trailing Usage chunk after finish_reason must not be truncated by guard_terminal"
        );
    }

    #[tokio::test]
    async fn guard_terminal_preserves_thinking_block_and_trailing_usage_on_tool_calls() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan tool\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"ls\\\"}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n\
             data: [DONE]\n\n";
        let events = collect_guarded(body).await;

        assert!(events
            .iter()
            .any(|e| matches!(e, ProviderEvent::ToolUseEnd { id } if id == "call_1")));
        assert!(events.iter().any(|e| matches!(
            e,
            ProviderEvent::ThinkingBlock { text, token: ThinkingToken::None } if text == "plan tool"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            ProviderEvent::Usage(u) if u.input_tokens == 20 && u.output_tokens == 8
        )));
    }

    #[tokio::test]
    async fn guard_terminal_preserves_thinking_block_on_done_without_finish_reason() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"implicit stop\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: [DONE]\n\n";
        let events = collect_guarded(body).await;

        let thinking_pos = events
            .iter()
            .position(|e| matches!(
                e,
                ProviderEvent::ThinkingBlock { text, token: ThinkingToken::None } if text == "implicit stop"
            ))
            .expect("ThinkingBlock must survive guard_terminal");
        let stop_pos = events
            .iter()
            .position(|e| matches!(
                e,
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn
                }
            ))
            .expect("Stop must be present");
        assert!(thinking_pos < stop_pos);
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-llm -E 'test(reasoning_content_is_parsed_as_thinking_block) | test(guard_terminal_preserves_thinking_block)'
```
Expected: FAIL (all 4 tests fail because `ThinkingBlock` is emitted after `Stop` and dropped by `guard_terminal`).

- [ ] **Step 3: Implement `flush_reasoning_block` before `Stop` in `openai/stream.rs`**

1. In `impl OpenaiParser` of `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs` (right after `finish_tool_calls`, around line 141), add:

```rust
    /// Flush accumulated `reasoning_content` as a single `ThinkingBlock`.
    ///
    /// Must be called **before** pushing `ProviderEvent::Stop` so downstream
    /// `guard_terminal` (which latches on `Stop`) never drops the block or
    /// terminates the stream before a trailing `Usage` chunk arrives.
    fn flush_reasoning_block(&mut self, events: &mut Vec<ProviderEvent>) {
        if !self.reasoning_buffer.is_empty() {
            events.push(ProviderEvent::ThinkingBlock {
                text: std::mem::take(&mut self.reasoning_buffer),
                token: yi_agent_core::ThinkingToken::None,
            });
        }
    }
```

2. Update the `[DONE]` branch (lines 146–162):

```rust
        if frame.data == "[DONE]" {
            if self.stopped {
                return Ok(vec![]);
            }
            self.stopped = true;
            let mut events = Vec::new();
            // 流结束：整条消息的 reasoning 汇总为一个块，且必须在 Stop 之前发出。
            self.flush_reasoning_block(&mut events);
            events.push(ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            });
            return Ok(events);
        }
```

3. Update the `finish_reason` branch (lines 277–321):

```rust
                if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str) {
                    if self.stopped {
                        continue;
                    }
                    match finish {
                        "stop" => {
                            self.stopped = true;
                            self.flush_reasoning_block(&mut events);
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::EndTurn,
                            });
                        }
                        "length" => {
                            self.stopped = true;
                            self.flush_reasoning_block(&mut events);
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::MaxTokens,
                            });
                        }
                        "tool_calls" => {
                            self.stopped = true;
                            self.finish_tool_calls(&mut events);
                            self.flush_reasoning_block(&mut events);
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::EndTurn,
                            });
                        }
                        other => {
                            self.stopped = true;
                            self.flush_reasoning_block(&mut events);
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::Other(other.to_string()),
                            });
                        }
                    }
                }
            }
        }

        Ok(events)
```

- [ ] **Step 4: Run `yi-agent-llm` tests to verify all pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-llm
```
Expected: PASS (all existing + 4 updated/new tests green).

- [ ] **Step 5: Update project management docs and run `cargo fmt --all` + `just ci-fast`**

Update `docs/project-management/yi-agent-llm.md` to record that `OpenaiParser` emits `ThinkingBlock` before `Stop` so `guard_terminal` preserves both `ThinkingBlock` and trailing `Usage` chunks (with code paths and `cargo nextest` test names as verifiable criteria).

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: PASS (all green).

- [ ] **Step 6: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs docs/project-management/yi-agent-llm.md
git commit -m "fix(llm): emit ThinkingBlock before Stop in OpenAI Chat stream parser"
```

---

### Task 2: Full CI Verification Before Merge

- [ ] **Step 1: Run `just ci` in `yi-agent-rs/`**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: PASS (all green).
