# Prefill Speed Cache Exclusion Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Compute desktop inference prefill speed from actual uncached prefill tokens (`prompt_total_tokens - cache_read_input_tokens`) divided by server-measured `ttft_ms`, skip speed updates on 100% cache hits (`0` uncached tokens), and only update prefill speed once real usage arrives on call completion.

**Architecture:** Add `TokenUsage::uncached_prefill_tokens()` in `yi-agent-core` (which knows each provider's `input_tokens_exclude_cache` semantics), propagate `prefill_tokens: Option<u64>` through `AgentEvent::InferenceCallCompleted` and `Notification::InferenceCompleted` (regenerating ts-rs bindings), and update `InferenceTelemetryStore` in `desktop` to remove the first-delta `prefillEst` preview and settle strictly from real usage while skipping `0`/missing values.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-app-server`, `ts-rs`, `cargo nextest`), TypeScript / Vitest (`desktop`).

## Global Constraints

- Follow worktree workflow and never commit directly on `main`.
- Commit messages must use conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.
- Do not change `ttft_ms` timing boundaries, `decode` speed formulas, `TokenUsage::prompt_total_tokens()` context-window semantics, or TUI statusbar behavior.
- Regenerate TS bindings under `desktop/src/lib/generated/` whenever `protocol.rs` changes so `just bindings-check` passes.
- Before completing: run `cargo fmt --all` and `just ci` in `yi-agent-rs/`, and `npm test` + `npx tsc --noEmit` in `desktop/`.

---

### Task 1: Add `TokenUsage::uncached_prefill_tokens()` and emit `prefill_tokens` in `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs:96-109`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:506-516`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:3253-3265`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:3820-3845` (test pattern match if exhaustive)
- Test: `yi-agent-rs/crates/yi-agent-core/src/provider.rs` (unit tests module)

**Interfaces:**
- Consumes: `TokenUsage::prompt_total_tokens(&self) -> u32`, `TokenUsage.cache_read_input_tokens: Option<u32>`.
- Produces:
  - `TokenUsage::uncached_prefill_tokens(&self) -> u32`
  - `AgentEvent::InferenceCallCompleted { call_seq: u32, model: String, input_tokens: Option<u64>, prefill_tokens: Option<u64>, output_tokens: Option<u64>, ttft_ms: Option<u64>, decode_ms: u64, total_ms: u64, aborted: bool }`

- [ ] **Step 1: Write failing unit tests for `TokenUsage::uncached_prefill_tokens`**

In `yi-agent-rs/crates/yi-agent-core/src/provider.rs` (inside the existing `#[cfg(test)] mod tests`), add:

```rust
#[test]
fn uncached_prefill_tokens_subtracts_cache_read_for_openai_and_anthropic() {
    // OpenAI style: input_tokens includes cache_read
    let openai_partial = TokenUsage {
        input_tokens: 10_000,
        output_tokens: 200,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: Some(8_000),
        reasoning_tokens: None,
        input_tokens_exclude_cache: false,
    };
    assert_eq!(openai_partial.uncached_prefill_tokens(), 2_000);

    // OpenAI 100% cache hit
    let openai_full_hit = TokenUsage {
        input_tokens: 10_000,
        output_tokens: 50,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: Some(10_000),
        reasoning_tokens: None,
        input_tokens_exclude_cache: false,
    };
    assert_eq!(openai_full_hit.uncached_prefill_tokens(), 0);

    // OpenAI malformed cache_read > input_tokens saturates at 0
    let openai_underflow = TokenUsage {
        input_tokens: 100,
        output_tokens: 10,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: Some(250),
        reasoning_tokens: None,
        input_tokens_exclude_cache: false,
    };
    assert_eq!(openai_underflow.uncached_prefill_tokens(), 0);

    // Anthropic native: input_tokens excludes cache_read and cache_creation;
    // cache_creation still requires prefill computation, cache_read does not.
    let anthropic_mixed = TokenUsage {
        input_tokens: 500,
        output_tokens: 100,
        cache_creation_input_tokens: Some(1_500),
        cache_read_input_tokens: Some(8_000),
        reasoning_tokens: None,
        input_tokens_exclude_cache: true,
    };
    assert_eq!(anthropic_mixed.uncached_prefill_tokens(), 2_000);

    // Anthropic 100% cache hit (input=0, cache_creation=0, cache_read=8000)
    let anthropic_full_hit = TokenUsage {
        input_tokens: 0,
        output_tokens: 50,
        cache_creation_input_tokens: Some(0),
        cache_read_input_tokens: Some(8_000),
        reasoning_tokens: None,
        input_tokens_exclude_cache: true,
    };
    assert_eq!(anthropic_full_hit.uncached_prefill_tokens(), 0);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(uncached_prefill_tokens)'`
Expected: FAIL to compile with `no method named uncached_prefill_tokens found for struct TokenUsage`.

- [ ] **Step 3: Implement `TokenUsage::uncached_prefill_tokens` and add `prefill_tokens` to `AgentEvent::InferenceCallCompleted`**

1. In `yi-agent-rs/crates/yi-agent-core/src/provider.rs`, right after `prompt_total_tokens(&self)`:

```rust
    /// 本次请求实际需要 prefill 计算的 token 数（总 prompt 长度减去缓存读取命中）。
    ///
    /// - OpenAI 系（`input_tokens_exclude_cache == false`）：
    ///   `prompt_total_tokens() == input_tokens`，减去 `cache_read_input_tokens`
    ///   得到未命中缓存的新增 prefill token 数。
    /// - Anthropic 原生（`input_tokens_exclude_cache == true`）：
    ///   `prompt_total_tokens() == input_tokens + cache_read + cache_creation`，
    ///   减去 `cache_read_input_tokens` 得到 `input_tokens + cache_creation`
    ///   （首次写入缓存的 token 同样需要本次 prefill 计算）。
    pub fn uncached_prefill_tokens(&self) -> u32 {
        self.prompt_total_tokens()
            .saturating_sub(self.cache_read_input_tokens.unwrap_or(0))
    }
```

2. In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
   - Add `prefill_tokens: Option<u64>,` to `AgentEvent::InferenceCallCompleted` right after `input_tokens: Option<u64>,`.
   - In `emit_inference_completed` (`agent.rs:3254-3263`), set:
     ```rust
     input_tokens: usage.map(|u| u64::from(u.input_tokens)),
     prefill_tokens: usage.map(|u| u64::from(u.uncached_prefill_tokens())),
     ```
   - Update any exhaustive pattern match on `AgentEvent::InferenceCallCompleted` inside `agent.rs` (e.g., line ~3825) to match `prefill_tokens` or `..`, and add a test assertion verifying `prefill_tokens` equals `uncached_prefill_tokens()` when usage has `cache_read_input_tokens`.

- [ ] **Step 4: Run `yi-agent-core` tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-core`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/provider.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): emit uncached prefill_tokens on InferenceCallCompleted"
```

---

### Task 2: Propagate `prefill_tokens` through `yi-agent-app-server` and regenerate TS bindings

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:776-796`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:2500-2525` (existing test)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:729-752`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:1095-1165` (existing tests)
- Regenerate: `desktop/src/lib/generated/Notification.ts`

**Interfaces:**
- Consumes: `AgentEvent::InferenceCallCompleted { ..., prefill_tokens: Option<u64>, ... }` from Task 1.
- Produces:
  - `Notification::InferenceCompleted { ..., prefill_tokens: Option<u64>, ... }`
  - Updated `desktop/src/lib/generated/Notification.ts` with `prefill_tokens?: number` on `thread/inference/completed`.

- [ ] **Step 1: Update/add failing tests in `protocol.rs` and `translate.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` (around lines 1097 and 1145), include `prefill_tokens: Some(120)` (and add a test case with `prefill_tokens: Some(0)` for 100% cache hit) in `AgentEvent::InferenceCallCompleted` and assert `Notification::InferenceCompleted` carries the exact `prefill_tokens` value.
2. In `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` (around line 2504), set `prefill_tokens: Some(0)` on `Notification::InferenceCompleted` and assert the serialized JSON contains `"prefill_tokens":0` (confirming `Some(0)` is NOT omitted, while `None` IS omitted).

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(inference)'`
Expected: FAIL to compile because `Notification::InferenceCompleted` has no field `prefill_tokens`.

- [ ] **Step 3: Add `prefill_tokens` to `Notification::InferenceCompleted` and forward in `translate.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` (`Notification::InferenceCompleted`, right after `input_tokens`):

```rust
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        prefill_tokens: Option<u64>,
```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` (`AgentEvent::InferenceCallCompleted` arm):

```rust
            AgentEvent::InferenceCallCompleted {
                call_seq,
                model,
                input_tokens,
                prefill_tokens,
                output_tokens,
                ttft_ms,
                decode_ms,
                total_ms,
                aborted,
            } => {
                if (self.inference_telemetry_gate)() {
                    out.push(Notification::InferenceCompleted {
                        thread_id: self.thread_id.clone(),
                        call_seq,
                        model,
                        input_tokens,
                        prefill_tokens,
                        output_tokens,
                        ttft_ms,
                        decode_ms,
                        total_ms,
                        aborted,
                    });
                }
            }
```

- [ ] **Step 4: Regenerate TS bindings and run `yi-agent-app-server` tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server export_bindings && just test-crate yi-agent-app-server
```
Expected: `desktop/src/lib/generated/Notification.ts` updates with `prefill_tokens?: number` on `thread/inference/completed`, and all `yi-agent-app-server` tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs yi-agent-rs/crates/yi-agent-app-server/src/translate.rs desktop/src/lib/generated/Notification.ts
git commit -m "feat(app-server): expose prefill_tokens in thread/inference/completed"
```

---

### Task 3: Update Desktop telemetry store and notification router to use real uncached `prefillTokens` only

**Files:**
- Modify: `desktop/src/hooks/useNotificationRouter.ts:301-310`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:122-136`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:365-380`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:430-447`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts:488-694`

**Interfaces:**
- Consumes: `Notification` `thread/inference/completed` `params.prefill_tokens?: number` from Task 2.
- Produces:
  - `CallCompletedPayload` with `prefillTokens?: number | null`
  - `InferenceTelemetryStore` prefill speed behavior: no first-delta estimate, settle from real usage only, skip update on `0` (100% cache hit) or `null` usage.

- [ ] **Step 1: Update existing tests and add failing tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

In `desktop/src/lib/inferenceTelemetry.test.ts` inside `describe("InferenceTelemetryStore prefill/decode speeds and per-thread retention", ...)`:

1. Update the first test (`line 489`) to expect `duringDecode.prefillTokPerSec` to be `null` on first delta (while `duringDecode.lastTtftMs` is still `250`), and settle only on `onCallCompleted` using `prefillTokens`:
   ```ts
   it("waits for authoritative completion usage before updating prefillTokPerSec and uses prefillTokens", () => {
     let now = 1000;
     const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

     store.onCallStarted("t1", { model: "claude-x", prefillEst: 1000 });
     expect(store.snapshot("t1").prefillTokPerSec).toBeNull();

     now = 1250; // First delta: record TTFT preview, but do not estimate prefillTokPerSec from prefillEst.
     store.onDelta("t1", "text", "hello");
     const duringDecode = store.snapshot("t1");
     expect(duringDecode.prefillTokPerSec).toBeNull();
     expect(duringDecode.lastTtftMs).toBe(250);
     expect(duringDecode.decodeTokPerSec).toBe(duringDecode.liveTokPerSec);

     now = 2250;
     store.onCallCompleted("t1", {
       inputTokens: 10000,
       prefillTokens: 1200,
       outputTokens: 200,
       ttftMs: 300, // 1200 / 0.3s = 4000 tok/s (not 10000 / 0.3s)
       decodeMs: 1000,
       totalMs: 1300,
       aborted: false,
     });
     const settled = store.snapshot("t1");
     expect(settled.prefillTokPerSec).toBeCloseTo(4000, 1);
     expect(settled.decodeTokPerSec).toBeCloseTo(200, 1);
     expect(settled.lastTtftMs).toBe(300);
   });
   ```

2. Add tests for 100% cache hit (`prefillTokens: 0`), missing usage (`prefillTokens: null, inputTokens: null`), and legacy fallback (`prefillTokens: undefined` with `inputTokens` present):
   ```ts
   it("skips updating prefillTokPerSec on 100% cache hit (prefillTokens === 0) and keeps previous value", () => {
     let now = 0;
     const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

     // First call: 100% cache hit when no prior speed exists => stays null, does NOT fall back to prefillEst.
     store.onCallStarted("t1", { model: "gpt-x", prefillEst: 5000 });
     now = 200;
     store.onDelta("t1", "text", "hi");
     now = 500;
     store.onCallCompleted("t1", {
       inputTokens: 5000,
       prefillTokens: 0,
       outputTokens: 50,
       ttftMs: 200,
       decodeMs: 300,
       totalMs: 500,
       aborted: false,
     });
     expect(store.snapshot("t1").prefillTokPerSec).toBeNull();

     // Second call: real uncached prefill => updates to 2000 / 0.5s = 4000 tok/s.
     store.onCallStarted("t1", { model: "gpt-x", prefillEst: 7000 });
     now = 1500;
     store.onCallCompleted("t1", {
       inputTokens: 7000,
       prefillTokens: 2000,
       outputTokens: 100,
       ttftMs: 500,
       decodeMs: 500,
       totalMs: 1000,
       aborted: false,
     });
     expect(store.snapshot("t1").prefillTokPerSec).toBeCloseTo(4000, 1);

     // Third call: 100% cache hit => skips update, keeps 4000 tok/s.
     store.onCallStarted("t1", { model: "gpt-x", prefillEst: 7100 });
     now = 2000;
     store.onCallCompleted("t1", {
       inputTokens: 7100,
       prefillTokens: 0,
       outputTokens: 100,
       ttftMs: 150,
       decodeMs: 350,
       totalMs: 500,
       aborted: false,
     });
     expect(store.snapshot("t1").prefillTokPerSec).toBeCloseTo(4000, 1);
   });

   it("does not fall back to prefillEst when completion has no real usage", () => {
     let now = 0;
     const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

     store.onCallStarted("t1", { model: "claude-x", prefillEst: 4000 });
     now = 200;
     store.onDelta("t1", "text", "a");
     now = 500;
     store.onCallCompleted("t1", {
       inputTokens: null,
       prefillTokens: null,
       outputTokens: null,
       ttftMs: 200,
       decodeMs: 300,
       totalMs: 500,
       aborted: false,
     });
     expect(store.snapshot("t1").prefillTokPerSec).toBeNull();
   });
   ```

- [ ] **Step 2: Run Vitest to verify tests fail**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL on the new assertions (first delta currently sets `4000` instead of `null`; `prefillTokens: 0` currently falls back to `inputTokens` / `prefillEst`).

- [ ] **Step 3: Implement changes in `inferenceTelemetry.ts` and `useNotificationRouter.ts`**

1. In `desktop/src/lib/inferenceTelemetry.ts`:
   - Add `prefillTokens?: number | null;` to `CallCompletedPayload` (`lines 128-135`).
   - In `onDelta` (`lines 365-379`), remove `prefillTokPerSec` estimation and keep only `lastTtftMs`:
     ```ts
     // 首字到达 = Prefill 阶段结束。先记录前端观测到的等待时长供 TTFT 展示；
     // Prefill 速率必须等到调用结算拿到服务端扣减缓存后的真实 usage 再更新，
     // 避免高缓存命中场景下用全量估算算出虚高读数。
     if (!state.prefillMeasuredThisCall) {
       state.prefillMeasuredThisCall = true;
       if (state.callStartedAt != null) {
         const elapsedMs = now - state.callStartedAt;
         if (elapsedMs > 0) {
           state.lastTtftMs = elapsedMs;
         }
       }
     }
     ```
   - In `onCallCompleted` (`lines 434-446`), settle from `prefillTokens` (compat fallback to `inputTokens` only when `prefillTokens === undefined`), never falling back to `currentPrefillEst`:
     ```ts
     // 权威 Prefill 速率：使用服务端扣减缓存命中后的 `prefillTokens`
     // （老版本后端未下发该字段时兼容回退到 `inputTokens`）。
     // 100% 命中缓存（0）或本次无真实 usage 时跳过更新，保留上一次有效读数，
     // 不再回退到全量 `currentPrefillEst`。
     const rawPrefillTokens =
       payload.prefillTokens !== undefined
         ? payload.prefillTokens
         : payload.inputTokens;
     const prefillTokens = positiveFinite(rawPrefillTokens);
     if (
       ttftMs != null &&
       Number.isFinite(ttftMs) &&
       ttftMs > 0 &&
       prefillTokens != null
     ) {
       const rate = prefillTokens / (ttftMs / 1000);
       if (Number.isFinite(rate)) {
         state.prefillTokPerSec = rate;
       }
     }
     ```

2. In `desktop/src/hooks/useNotificationRouter.ts` (`lines 301-310`):
   ```ts
              case "thread/inference/completed":
                store.onCallCompleted(n.params.thread_id, {
                  outputTokens: n.params.output_tokens ?? null,
                  inputTokens: n.params.input_tokens ?? null,
                  ...(n.params.prefill_tokens !== undefined
                    ? { prefillTokens: n.params.prefill_tokens }
                    : {}),
                  ttftMs: n.params.ttft_ms ?? null,
                  decodeMs: n.params.decode_ms,
                  totalMs: n.params.total_ms,
                  aborted: n.params.aborted,
                });
                break;
   ```

- [ ] **Step 4: Run Desktop tests and type check**

Run: `cd desktop && npm test -- --run && npx tsc --noEmit`
Expected: PASS (0 failures, 0 type errors).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts desktop/src/hooks/useNotificationRouter.ts
git commit -m "fix(desktop): compute prefill speed from real uncached tokens only"
```

---

### Task 4: Full CI verification

**Files:**
- Verify only (no code edits unless formatting/lint fixes are needed).

- [ ] **Step 1: Format and run Rust CI**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All CI checks (including `bindings-check`, `lint`, `test`, `build`) PASS.

- [ ] **Step 2: Run Desktop test suite**

Run:
```bash
cd desktop && npm test -- --run && npx tsc --noEmit
```
Expected: PASS.
