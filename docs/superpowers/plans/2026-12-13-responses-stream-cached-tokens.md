# OpenAI Responses Stream Cached Tokens Parsing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Parse `input_tokens_details.cached_tokens` (and Anthropic-style pass-through cache fields) inside `yi-agent-llm`'s OpenAI Responses SSE parser so `/v1/responses` models accurately report `cache_read_input_tokens` and `cache_creation_input_tokens`.

**Architecture:** Update the single conversion function `usage_from(usage: &Value) -> TokenUsage` in `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` to mirror the Chat Completions channel's cache-token extraction (`openai/stream.rs:201-232`), using explicit struct construction so future `TokenUsage` fields cannot be silently defaulted. Both `response.completed` and `response.incomplete` already delegate to `usage_from`, so no event-routing changes are required.

**Tech Stack:** Rust (`yi-agent-llm`, `serde_json`, `tokio::test`, `just` / `cargo nextest`).

## Global Constraints

- Follow repository branch/worktree rules: work on a dedicated branch/worktree, never commit directly on `main`.
- Commit message must follow conventional commits style (`fix: ...`), <= 72 chars on first line, and must NOT include `Co-Authored-By: Claude ...`.
- Before committing, run `cargo fmt --all` and `just ci` inside `yi-agent-rs/` and verify all checks pass.
- Do not modify `TokenUsage` in `yi-agent-core`, `openai/stream.rs`, `anthropic/stream.rs`, storage, protocol, or frontend files.
- Keep `input_tokens_exclude_cache: false` because OpenAI Responses `input_tokens` already includes cached tokens.

---

### Task 1: Parse cached token fields in `responses::stream::usage_from` with TDD

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs:289-313`
- Test: `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs:960-986`

**Interfaces:**
- Consumes: `yi_agent_core::provider::TokenUsage` (`input_tokens: u32`, `output_tokens: u32`, `cache_creation_input_tokens: Option<u32>`, `cache_read_input_tokens: Option<u32>`, `reasoning_tokens: Option<u32>`, `input_tokens_exclude_cache: bool`).
- Produces: `fn usage_from(usage: &Value) -> TokenUsage` returning populated `cache_creation_input_tokens` and `cache_read_input_tokens` for both `response.completed` and `response.incomplete` SSE events.

- [ ] **Step 1: Write the failing unit tests**

Append the following four tests inside `#[cfg(test)] mod tests` right before the closing `}` at the end of `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs`:

```rust
    #[tokio::test]
    async fn parses_input_tokens_details_cached_tokens() {
        let body = "event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":15231,\"output_tokens\":42,\"input_tokens_details\":{\"cached_tokens\":13174},\"output_tokens_details\":{\"reasoning_tokens\":12}}}}\n\n";
        let events = collect(body).await;
        let usage = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Usage(u) => Some(u),
                _ => None,
            })
            .expect("expected Usage event");
        assert_eq!(usage.input_tokens, 15_231);
        assert_eq!(usage.output_tokens, 42);
        assert_eq!(usage.cache_creation_input_tokens, None);
        assert_eq!(usage.cache_read_input_tokens, Some(13_174));
        assert_eq!(usage.reasoning_tokens, Some(12));
        assert!(!usage.input_tokens_exclude_cache);

        // Explicit 0 must remain Some(0), distinct from absent (None).
        let zero_body = "event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3302,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":0}}}}\n\n";
        let zero_events = collect(zero_body).await;
        let zero_usage = zero_events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Usage(u) => Some(u),
                _ => None,
            })
            .expect("expected Usage event for zero cached_tokens");
        assert_eq!(zero_usage.cache_read_input_tokens, Some(0));
        assert_eq!(zero_usage.cache_creation_input_tokens, None);
    }

    #[tokio::test]
    async fn absent_input_tokens_details_leaves_cache_fields_none() {
        for usage_json in [
            r#"{"input_tokens":100,"output_tokens":20}"#,
            r#"{"input_tokens":100,"output_tokens":20,"input_tokens_details":null}"#,
            r#"{"input_tokens":100,"output_tokens":20,"input_tokens_details":{}}"#,
        ] {
            let body = format!(
                "event: response.completed\n\
                 data: {{\"type\":\"response.completed\",\"response\":{{\"usage\":{usage_json}}}}}\n\n"
            );
            let events = collect(&body).await;
            let usage = events
                .iter()
                .find_map(|e| match e {
                    ProviderEvent::Usage(u) => Some(u),
                    _ => None,
                })
                .expect("expected Usage event");
            assert_eq!(usage.cache_creation_input_tokens, None, "usage={usage_json}");
            assert_eq!(usage.cache_read_input_tokens, None, "usage={usage_json}");
        }
    }

    #[tokio::test]
    async fn anthropic_style_cache_fields_take_precedence_in_responses_usage() {
        let body = "event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1000,\"output_tokens\":50,\"cache_creation_input_tokens\":50,\"cache_read_input_tokens\":200,\"input_tokens_details\":{\"cached_tokens\":999}}}}\n\n";
        let events = collect(body).await;
        let usage = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Usage(u) => Some(u),
                _ => None,
            })
            .expect("expected Usage event");
        assert_eq!(usage.cache_creation_input_tokens, Some(50));
        assert_eq!(usage.cache_read_input_tokens, Some(200));
        assert!(!usage.input_tokens_exclude_cache);
    }

    #[tokio::test]
    async fn incomplete_response_usage_parses_cached_tokens() {
        let body = "event: response.incomplete\n\
            data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":5533,\"output_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":3476}}}}\n\n";
        let events = collect(body).await;
        assert_eq!(events.len(), 2, "events: {events:?}");
        match &events[0] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 5_533);
                assert_eq!(u.output_tokens, 100);
                assert_eq!(u.cache_read_input_tokens, Some(3_476));
                assert_eq!(u.cache_creation_input_tokens, None);
                assert!(!u.input_tokens_exclude_cache);
            }
            other => panic!("expected Usage before Stop, got: {other:?}"),
        }
        assert!(matches!(
            events[1],
            ProviderEvent::Stop {
                reason: StopReason::MaxTokens
            }
        ));
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(/cached_tokens|cache_fields/)'
```
Expected: FAIL — `parses_input_tokens_details_cached_tokens`, `anthropic_style_cache_fields_take_precedence_in_responses_usage`, and `incomplete_response_usage_parses_cached_tokens` fail because `cache_read_input_tokens` is `None` instead of `Some(...)`.

- [ ] **Step 3: Implement cache token extraction in `usage_from`**

Replace `usage_from` (lines 289–313) in `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` with:

```rust
/// `response.usage` → `TokenUsage`。
///
/// - `reasoning_tokens` 取自 `output_tokens_details.reasoning_tokens`。
/// - 缓存字段对齐 Chat 通道（`openai/stream.rs`）：优先读取网关可能透传的
///   Anthropic 风格顶层字段 `cache_creation_input_tokens` / `cache_read_input_tokens`，
///   否则回退到 OpenAI Responses 标准字段 `input_tokens_details.cached_tokens`。
fn usage_from(usage: &Value) -> TokenUsage {
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let cache_creation_input_tokens = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let cache_read_input_tokens = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .map(|v| v as u32)
        .or_else(|| {
            usage
                .get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .map(|v| v as u32)
        });
    let reasoning_tokens = usage
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    TokenUsage {
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        reasoning_tokens,
        // OpenAI 的 `input_tokens` 已包含缓存命中，不是相加关系。
        input_tokens_exclude_cache: false,
    }
}
```

- [ ] **Step 4: Run targeted and crate-wide tests to verify they pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(/cached_tokens|cache_fields/)' && just test-crate yi-agent-llm
```
Expected: All 4 new tests and the full `yi-agent-llm` crate test suite PASS.

- [ ] **Step 5: Format, run full CI gate, and commit**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` exits 0 with all gates green.

Then stage and commit:
```bash
git add yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs
git commit -m "fix(llm): parse cached_tokens in openai responses stream usage"
```
