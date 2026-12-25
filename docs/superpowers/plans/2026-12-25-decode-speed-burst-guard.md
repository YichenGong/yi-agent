# Decode Speed Burst Guard & ToolUseStart TTFT Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate false 7000+ tok/s decode speed spikes caused by upstream-buffered tool-call bursts by recording TTFT on `ToolUseStart` in Rust and guarding both live-window and settlement calculations in the desktop telemetry store.

**Architecture:** Two coordinated layers with zero wire-protocol changes: (1) in `yi-agent-core`, `ProviderEvent::ToolUseStart` calls `mark_first_token` so `decode_ms` preserves argument-generation time when providers emit tool headers before buffering arguments; (2) in `desktop/src/lib/inferenceTelemetry.ts`, align `LIVE_WINDOW_MS` to `1000ms`, exclude oversized single-frame burst deltas from the live rate window while still rendering them in the waterfall, and skip distorted decode/prefill rate updates in `onCallCompleted` when a call exhibits buffered-burst characteristics.

**Tech Stack:** Rust (`yi-agent-core`, tokio, nextest), TypeScript, Vitest (`desktop/`).

## Global Constraints

- Follow worktree workflow and never commit directly on `main`.
- Commit messages must use conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.
- Do not modify wire protocol (`yi-agent-app-server/src/protocol.rs` or `translate.rs`).
- Do not hardcode a max tok/s ceiling; genuinely fast streaming models (e.g. 2000 tok/s over many small deltas) must not be clipped or rejected.
- Do not use `outputTokens / totalMs` as a fallback decode rate.
- Keep waterfall rendering and objective `calls` / `outputTokens` / `decodeMs` fields intact even when a call's rate update is skipped.
- Before completing: run `cd desktop && npm test -- --run && npx tsc --noEmit` and `cd yi-agent-rs && cargo fmt --all && just ci`.

---

### Task 1: Trigger `mark_first_token` on `ProviderEvent::ToolUseStart` in `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:3296-3325`
- Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs` (unit tests module near existing `InferenceCallCompleted` tests around line 3750-3860)

**Interfaces:**
- Consumes: `ProviderEvent::ToolUseStart`, `mark_first_token(&Arc<Mutex<Option<std::time::Instant>>>, bool)`.
- Produces: `AgentEvent::InferenceCallCompleted` emits `ttft_ms` measured to `ToolUseStart` and `decode_ms` covering any delay between `ToolUseStart` and buffered `ToolUseDelta`.

- [ ] **Step 1: Write the failing Rust unit test in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`**

Locate the existing inference telemetry tests (around `SlowScriptProvider` / `InferenceCallCompleted` near lines 3750-3860) and add a test using `accumulate_provider_stream` directly (or the existing stream harness):

```rust
    #[tokio::test]
    async fn tool_use_start_marks_first_token_before_buffered_arguments_arrive() {
        let (tx, _rx) = crate::agent::EventTx::channel(32);
        let started = std::time::Instant::now();
        let first_token_at = Arc::new(std::sync::Mutex::new(None));

        let stream = futures::stream::unfold(0u8, |step| async move {
            match step {
                0 => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    Some((
                        Ok(ProviderEvent::ToolUseStart {
                            id: "call_1".into(),
                            name: "write".into(),
                        }),
                        1,
                    ))
                }
                1 => {
                    // Simulate provider buffering tool arguments for 120ms before flushing in one chunk.
                    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    Some((
                        Ok(ProviderEvent::ToolUseDelta {
                            id: "call_1".into(),
                            partial_json: r#"{"path":"a.txt","content":"hello"}"#.into(),
                        }),
                        2,
                    ))
                }
                2 => Some((
                    Ok(ProviderEvent::ToolUseEnd {
                        id: "call_1".into(),
                    }),
                    3,
                )),
                3 => Some((
                    Ok(ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    }),
                    4,
                )),
                _ => None,
            }
        });

        let result = accumulate_provider_stream(
            Box::pin(stream),
            &tx,
            "test-model",
            None,
            Arc::clone(&first_token_at),
        )
        .await;
        assert!(result.is_ok(), "stream should accumulate cleanly: {result:?}");

        let completed_at = std::time::Instant::now();
        let ft = first_token_taken(&first_token_at).expect("first_token_at must be set");
        let ttft_ms = ft.saturating_duration_since(started).as_millis() as u64;
        let total_ms = completed_at.saturating_duration_since(started).as_millis() as u64;
        let decode_ms = total_ms.saturating_sub(ttft_ms);

        assert!(
            decode_ms >= 80,
            "decode_ms should include the 120ms argument-buffering delay after ToolUseStart, got decode_ms={decode_ms} ttft_ms={ttft_ms} total_ms={total_ms}"
        );
    }
```

- [ ] **Step 2: Run the new test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(tool_use_start_marks_first_token_before_buffered_arguments_arrive)'`
Expected: FAIL because `ToolUseStart` does not call `mark_first_token`, so `first_token_at` is set only when `ToolUseDelta` arrives and `decode_ms` is near 0 (< 80ms).

- [ ] **Step 3: Implement `ToolUseStart` first-token marking in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`**

**Implementation note (deviation, accepted):** `crate::provider::accumulate_stream_guarded` consumes `ProviderEvent::ToolUseStart` internally (it opens the tool-call entry at `provider.rs:373-391`) and never forwards it to `on_event`, so a `ToolUseStart` arm in the `on_event` match below is unreachable dead code. Tap the raw stream in `accumulate_provider_stream` with `StreamExt::map` instead:

```rust
    let stream = stream.map({
        let first_token_at = Arc::clone(&first_token_at);
        move |event| {
            if matches!(event, ProviderEvent::ToolUseStart { .. }) {
                mark_first_token(&first_token_at, true);
            }
            event
        }
    });
    let (content, end, last_usage) = crate::provider::accumulate_stream_guarded(
        stream.boxed(),
        ...
```

(Implemented in `agent.rs:3418-3426`; behavior is identical to the original arm — the tool header is the model's first token — and the scope stays limited to `agent.rs`.)

Also update the doc comment on `mark_first_token` (`lines 3194-3197`) to mention `ToolUseStart`:

```rust
/// Called for text, reasoning, tool-use start and tool-argument deltas: TTFT
/// means "the model produced its first token of any kind", not "the first
/// visible answer character". Only the first hit wins, so re-entering this on
/// every later delta is a cheap no-op.
```

- [ ] **Step 4: Run tests for `yi-agent-core` to verify pass**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(tool_use_start_marks_first_token_before_buffered_arguments_arrive)'`
Expected: PASS.

Run: `cd yi-agent-rs && just test-crate yi-agent-core`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "fix(core): mark first token on ToolUseStart for accurate decode_ms"
```

---

### Task 2: Align live window to 1000ms and guard single-frame burst deltas in `InferenceTelemetryStore`

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:151-275`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:318-397`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:600-637`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: `InferenceTelemetryStore.onDelta`, `computeLiveRate`, `estimateTokens`.
- Produces:
  - `LIVE_WINDOW_MS = 1000`
  - `MAX_LIVE_DELTA_TOKENS = 128`
  - Per-call delta counters `callDeltaCount` and `callMaxDeltaTokens` on `ThreadState` (consumed by Task 3 in `onCallCompleted`).
  - Burst deltas (`estimateTokens(text) > MAX_LIVE_DELTA_TOKENS`) still update waterfall and `lastTtftMs`, but do not enter `arrivals` or trigger `pushSampleIfDue`.

- [ ] **Step 1: Update existing 500ms-window tests and add burst-delta failing tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

1. Update the 3 existing tests that assert `LIVE_WINDOW_MS === 500` math to `1000ms`:
   - Test `"estimates live tok/s over a 500ms sliding window and moves prefill -> decode"` (lines 21-40):
     - Rename to `"estimates live tok/s over a 1000ms sliding window and moves prefill -> decode"`.
     - `100 ASCII chars => 25 heuristic tokens. 25 / 1.0s = 25 tok/s.` → `expect(snap.liveTokPerSec).toBeCloseTo(25, 6);`
     - Expiry check: `clock.now = 1100; expect(store.snapshot("t1").liveTokPerSec).toBeNull();`
   - Test `"shows the first live rate immediately, holds steady within 1000ms, and updates at 1000ms"` (lines 397-424):
     - `t=0`: 100 ASCII chars => 25 tokens / 1.0s = `25 tok/s`.
     - `t=300ms`: 300 ASCII chars (75 tokens, `<= 128`) => held at `25 tok/s`.
     - `t=999ms`: 200 ASCII chars (50 tokens) => held at `25 tok/s`.
     - `t=1000ms`: 200 ASCII chars (50 tokens). Arrivals in `(0, 1000]`: `t=300` (75) + `t=999` (50) + `t=1000` (50) = `175 tokens / 1.0s = 175 tok/s`.
   - Test `"clears displayed live rate immediately when the 500ms window expires"` (lines 426-443):
     - Rename to `"clears displayed live rate immediately when the 1000ms window expires"`.
     - `t=0`: 100 ASCII chars => `25 tok/s`.
     - `t=1100`: `> 1000ms` with no delta => `null`.
     - `t=1200`: 200 ASCII chars => 50 tokens / 1.0s = `50 tok/s`.
   - Test `"clears liveTokPerSec immediately on onCallCompleted so settled turnAvg takes over"` (lines 445-467):
     - `t=0`: 100 ASCII chars => `expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(25, 6);`
   - Test `"resets throttle timestamp on onCallStarted so a new call displays its first delta immediately"` (around line 508):
     - Verify any hardcoded `/ 0.5` expectation in this test and update to `/ 1.0` if present.

2. Add a new failing test for oversized single-frame burst deltas:

```ts
  it("excludes oversized single-frame burst deltas from liveTokPerSec and samples while keeping waterfall output", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 100;
    store.onDelta("t1", "text", "normal reply");
    clock.now = 1100;
    store.onCallCompleted("t1", {
      inputTokens: 400,
      outputTokens: 200,
      ttftMs: 100,
      decodeMs: 1000,
      totalMs: 1100,
      aborted: false,
    });
    const baselineSamples = store.snapshot("t1").samples.length;
    expect(store.snapshot("t1").decodeTokPerSec).toBeCloseTo(200, 6);

    // Next call receives a buffered file-write tool-call payload in a single frame (~3500 tokens).
    clock.now = 2000;
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 18000;
    store.onDelta("t1", "decode", `{"content":"${"a".repeat(14000)}"}`);

    const duringBurst = store.snapshot("t1");
    expect(duringBurst.phase).toBe("decode");
    expect(duringBurst.liveTokPerSec).toBeNull();
    // Falls back to previous valid decode rate instead of spiking to 7000+.
    expect(duringBurst.decodeTokPerSec).toBeCloseTo(200, 6);
    expect(duringBurst.samples.length).toBe(baselineSamples);
    expect(duringBurst.waterfall.length).toBeGreaterThan(0);
  });
```

- [ ] **Step 2: Run Vitest to verify the new test fails**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL because `LIVE_WINDOW_MS` is still `500` and `duringBurst.liveTokPerSec` spikes to ~7000.

- [ ] **Step 3: Implement `LIVE_WINDOW_MS = 1000`, `MAX_LIVE_DELTA_TOKENS`, and burst filtering in `desktop/src/lib/inferenceTelemetry.ts`**

1. Update constants (`lines 155-157`):
```ts
export const LIVE_WINDOW_MS = 1000;
export const LIVE_RATE_REFRESH_INTERVAL_MS = 1000;
export const SAMPLE_INTERVAL_MS = 500;
export const MAX_LIVE_DELTA_TOKENS = 128;
```

2. Add per-call delta tracking fields to `ThreadState` and `createThreadState`:
```ts
  /** 本次 LLM 调用收到的非空 delta 帧数。 */
  callDeltaCount: number;
  /** 本次 LLM 调用单帧最大估算 token 数，用于识别上游缓冲突发整包。 */
  callMaxDeltaTokens: number;
```
Initialize both to `0` in `createThreadState`, and reset both to `0` in `onTurnStarted`, `onTurnCompleted`, and `onCallStarted`.

3. Update `onDelta` (`lines 364-397`):
```ts
  onDelta(threadId: string, channel: WaterfallChannel, text: string): void {
    if (!text) return;
    const state = this.ensure(threadId);
    if (state.callCompleted) return;
    const now = this.now();

    if (state.phase !== "tool") {
      state.phase = "decode";
    }

    const tokens = estimateTokens(text);
    state.callDeltaCount += 1;
    if (tokens > state.callMaxDeltaTokens) {
      state.callMaxDeltaTokens = tokens;
    }

    const isBurstDelta = tokens > MAX_LIVE_DELTA_TOKENS;
    if (!isBurstDelta) {
      state.arrivals.push({ ts: now, tokens });
    }
    this.pruneArrivals(state, now);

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

    const readable = channel === "decode" ? state.formatter.push(text) : text;
    if (readable) {
      this.pushWaterfall(state, channel, readable);
    }

    if (!isBurstDelta) {
      this.pushSampleIfDue(state, now, false);
    }
    this.notify();
  }
```

- [ ] **Step 4: Run Vitest to verify all tests in `inferenceTelemetry.test.ts` pass**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "fix(desktop): align live decode window to 1s and filter burst deltas"
```

---

### Task 3: Skip distorted decode and prefill settlement rates on buffered-burst calls

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:155-185`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:399-500`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: `ThreadState.callDeltaCount`, `ThreadState.callMaxDeltaTokens`, `MAX_LIVE_DELTA_TOKENS` from Task 2.
- Produces: `BURST_MIN_DECODE_MS`, `BURST_SMALL_WINDOW_MIN_TOKENS`, `BURST_LARGE_DELTA_MIN_TOKENS`, `BURST_LARGE_DELTA_MAX_DECODE_MS`, and buffered-burst protection in `onCallCompleted`.

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

Add four test cases covering:
1. Buffered single-frame giant tool call completing in 500ms (`outputTokens: 3500, decodeMs: 500`) skips updating `decodeTokPerSec`, `turnAvgTokPerSec`, `peakTokPerSec`, `prefillTokPerSec`, and `samples`.
2. Tiny-denominator burst (`outputTokens: 500, decodeMs: 20`) skips updating rates even without prior deltas.
3. Buffered giant delta whose `decodeMs` was preserved by `ToolUseStart` (`outputTokens: 3500, decodeMs: 17000`) settles normally at `~205.9 tok/s`.
4. Genuine high-speed streaming (`outputTokens: 4000, decodeMs: 2000` over 400 small deltas of 10 tokens each) settles normally at `2000 tok/s`.

```ts
  it("skips distorted decode and prefill rates when a buffered burst call collapses decodeMs", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    // First call: normal streaming at 200 tok/s decode, 2000 tok/s prefill.
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 500;
    store.onDelta("t1", "text", "normal chunk");
    clock.now = 1500;
    store.onCallCompleted("t1", {
      inputTokens: 1000,
      prefillTokens: 1000,
      outputTokens: 200,
      ttftMs: 500,
      decodeMs: 1000,
      totalMs: 1500,
      aborted: false,
    });
    const baseline = store.snapshot("t1");
    expect(baseline.decodeTokPerSec).toBeCloseTo(200, 6);
    expect(baseline.prefillTokPerSec).toBeCloseTo(2000, 6);
    expect(baseline.peakTokPerSec).toBeCloseTo(200, 6);
    const baselineSamples = baseline.samples.length;

    // Second call: buffered 3500-token write-file call flushed in 1 giant delta with 500ms decodeMs.
    clock.now = 2000;
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 18500;
    store.onDelta("t1", "decode", `{"content":"${"x".repeat(14000)}"}`);
    clock.now = 19000;
    store.onCallCompleted("t1", {
      inputTokens: 1000,
      prefillTokens: 1000,
      outputTokens: 3500,
      ttftMs: 16500,
      decodeMs: 500,
      totalMs: 17000,
      aborted: false,
    });

    const afterBurst = store.snapshot("t1");
    expect(afterBurst.calls[afterBurst.calls.length - 1].tokPerSec).toBeNull();
    expect(afterBurst.lastOutputTokens).toBe(3500);
    expect(afterBurst.decodeTokPerSec).toBeCloseTo(200, 6);
    expect(afterBurst.turnAvgTokPerSec).toBeCloseTo(200, 6);
    expect(afterBurst.peakTokPerSec).toBeCloseTo(200, 6);
    expect(afterBurst.prefillTokPerSec).toBeCloseTo(2000, 6);
    expect(afterBurst.samples.length).toBe(baselineSamples);
  });

  it("skips tiny-denominator burst settlements (<50ms for >32 tokens)", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    store.onCallCompleted("t1", {
      inputTokens: 500,
      prefillTokens: 500,
      outputTokens: 500,
      ttftMs: 5000,
      decodeMs: 20,
      totalMs: 5020,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.calls[0].tokPerSec).toBeNull();
    expect(snap.decodeTokPerSec).toBeNull();
    expect(snap.peakTokPerSec).toBeNull();
    expect(snap.prefillTokPerSec).toBeNull();
    expect(snap.samples).toHaveLength(0);
  });

  it("still settles accurately when ToolUseStart preserved a realistic decodeMs (>=1000ms) despite a single buffered delta", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 17500;
    store.onDelta("t1", "decode", `{"content":"${"x".repeat(14000)}"}`);
    clock.now = 17600;
    store.onCallCompleted("t1", {
      inputTokens: 1000,
      prefillTokens: 1000,
      outputTokens: 3500,
      ttftMs: 500,
      decodeMs: 17000,
      totalMs: 17500,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.calls[0].tokPerSec).toBeCloseTo(3500 / 17, 4);
    expect(snap.decodeTokPerSec).toBeCloseTo(3500 / 17, 4);
    expect(snap.prefillTokPerSec).toBeCloseTo(2000, 4);
  });

  it("does not clip or reject genuinely fast streaming models (e.g. 2000 tok/s over small deltas)", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "fast-chip" });
    for (let i = 0; i < 400; i += 1) {
      clock.now = 100 + i * 5;
      // 40 ASCII chars => 10 heuristic tokens per frame (well below MAX_LIVE_DELTA_TOKENS).
      store.onDelta("t1", "text", "a".repeat(40));
    }
    clock.now = 2100;
    store.onCallCompleted("t1", {
      inputTokens: 1000,
      prefillTokens: 1000,
      outputTokens: 4000,
      ttftMs: 100,
      decodeMs: 2000,
      totalMs: 2100,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.calls[0].tokPerSec).toBeCloseTo(2000, 6);
    expect(snap.decodeTokPerSec).toBeCloseTo(2000, 6);
    expect(snap.peakTokPerSec).toBeCloseTo(2000, 6);
  });
```

- [ ] **Step 2: Run Vitest to verify the new tests fail**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL on the first two new tests (the buffered burst computes 7000 tok/s and 25000 tok/s).

- [ ] **Step 3: Implement `isBufferedBurstCall` in `desktop/src/lib/inferenceTelemetry.ts`**

1. Export the threshold constants near `MAX_LIVE_DELTA_TOKENS`:
```ts
export const BURST_MIN_DECODE_MS = 50;
export const BURST_SMALL_WINDOW_MIN_TOKENS = 32;
export const BURST_LARGE_DELTA_MIN_TOKENS = 64;
export const BURST_LARGE_DELTA_MAX_DECODE_MS = 1000;
```

2. Add `isBufferedBurstCall`:
```ts
function isBufferedBurstCall(
  outputTokens: number | null,
  decodeMs: number,
  callDeltaCount: number,
  callMaxDeltaTokens: number,
): boolean {
  if (outputTokens == null || !Number.isFinite(outputTokens) || outputTokens <= 0) {
    return false;
  }
  if (!Number.isFinite(decodeMs) || decodeMs <= 0) {
    return false;
  }
  if (decodeMs < BURST_MIN_DECODE_MS && outputTokens > BURST_SMALL_WINDOW_MIN_TOKENS) {
    return true;
  }
  if (
    callDeltaCount > 0 &&
    callMaxDeltaTokens > MAX_LIVE_DELTA_TOKENS &&
    outputTokens > BURST_LARGE_DELTA_MIN_TOKENS &&
    decodeMs < BURST_LARGE_DELTA_MAX_DECODE_MS
  ) {
    return true;
  }
  return false;
}
```

3. Update `onCallCompleted`:
   - Compute `const bufferedBurst = !aborted && isBufferedBurstCall(outputTokens, decodeMs, state.callDeltaCount, state.callMaxDeltaTokens);`.
   - Gate `tokPerSec` calculation with `!bufferedBurst`.
   - Gate `state.prefillTokPerSec` update with `!bufferedBurst`.
   - Compute `const settled = bufferedBurst ? null : (tokPerSec ?? live);` so burst calls never push a spike sample or overwrite `lastDecodeTokPerSec`.
   - Reset `state.callDeltaCount = 0; state.callMaxDeltaTokens = 0;` before `this.notify()`.

- [ ] **Step 4: Run frontend test suite and TypeScript type check**

Run: `cd desktop && npm test -- --run && npx tsc --noEmit`
Expected: PASS (0 failures, 0 type errors).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "fix(desktop): skip distorted decode/prefill rates on buffered burst calls"
```

---

### Task 4: Final Verification & CI Gate

**Files:**
- Verify only (no code edits expected unless formatting/linting flags an issue).

- [ ] **Step 1: Run Rust formatting and full CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS (all checks green).

- [ ] **Step 2: Run full desktop tests and type check**

Run: `cd desktop && npm test -- --run && npx tsc --noEmit`
Expected: PASS.
