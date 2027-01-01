# Inference Tool-Call Speed Spike Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate abnormally high `tok/s` readouts during tool calls in desktop inference telemetry by guarding against streamed-vs-reported token mismatch, tiny decode denominators, multi-frame live bursts, unsettled live-rate leakage, and stray/out-of-sequence frames.

**Architecture:** All changes are localized to `desktop/src/lib/inferenceTelemetry.ts` (rate accounting & burst/mismatch guards) and `desktop/src/hooks/notificationRouter.ts` (forwarding `call_seq`), with comprehensive unit tests in `desktop/src/lib/inferenceTelemetry.test.ts` and `desktop/src/hooks/notificationRouter.test.ts`. No backend protocol changes are needed.

**Tech Stack:** TypeScript, Vitest (`cd desktop && npm test`), `tsc` (`cd desktop && npm run typecheck`).

## Global Constraints

- Spec: `docs/superpowers/specs/2027-01-01-inference-tool-call-speed-spike-fix-design.md`.
- Do NOT modify backend Rust code or wire protocol; `callSeq` parameters on `InferenceTelemetryStore` remain optional for backward compatibility.
- Do NOT apply any hard `tok/s` ceiling clamp; genuinely fast streaming models (e.g., 2000 tok/s over steady small deltas) MUST continue to settle accurately.
- Do NOT alter `agentMessageIdsByThread` filtering in `notificationRouter.ts`.
- Keep all existing tests green; where legacy unit tests paired a 1–3 token placeholder delta (e.g. `"hello"` / `"normal chunk"`) with `outputTokens: 200` to simulate a normal streaming call, update those synthetic delta strings to realistic length so the test reflects a real streaming call.

---

### Task 1: Settlement Mismatch & Tiny-Denominator Guard

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:151-226`, `desktop/src/lib/inferenceTelemetry.ts:283-327`, `desktop/src/lib/inferenceTelemetry.ts:370-493`, `desktop/src/lib/inferenceTelemetry.ts:574-587`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Produces (exported constants in `desktop/src/lib/inferenceTelemetry.ts`):
  - `export const BURST_MISMATCH_MIN_OUTPUT_TOKENS = 24;`
  - `export const BURST_MISMATCH_MAX_RATIO = 2.5;`
- Internal state added to `ThreadState`:
  - `callStreamedTokens: number;`

- [ ] **Step 1: Write failing tests for tool-call mismatch and tiny-denominator settlements**

Append these test cases inside the `describe("InferenceTelemetryStore buffered burst settlement guard", ...)` block in `desktop/src/lib/inferenceTelemetry.test.ts` (before the closing `});` at line 1071):

```ts
  it("skips distorted short tool-call settlements when reported outputTokens far exceeds streamed tokens (HORIZON-DeepSeek shape)", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    // Baseline normal streaming call: ~300 tok/s (156 tokens in 520ms).
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "HORIZON-DeepSeek" });
    clock.now = 500;
    store.onDelta("t1", "text", "a".repeat(600)); // ~150 est tokens
    clock.now = 1020;
    store.onCallCompleted("t1", {
      inputTokens: 400,
      prefillTokens: 400,
      outputTokens: 156,
      ttftMs: 500,
      decodeMs: 520,
      totalMs: 1020,
      aborted: false,
    });
    const baselineSamples = store.snapshot("t1").samples.length;
    expect(store.snapshot("t1").decodeTokPerSec).toBeCloseTo(300, 4);

    // Short bash tool call: ~6.8 est streamed tokens, 40 outputTokens, 65ms decodeMs (5.9x mismatch).
    clock.now = 2000;
    store.onCallStarted("t1", { model: "HORIZON-DeepSeek" });
    clock.now = 2500;
    store.onDelta("t1", "decode", '{"command": "echo hello_1"}'); // 6.75 est tokens
    clock.now = 2565;
    store.onCallCompleted("t1", {
      inputTokens: 400,
      prefillTokens: 400,
      outputTokens: 40,
      ttftMs: 500,
      decodeMs: 65,
      totalMs: 565,
      aborted: false,
    });
    store.onToolTiming("t1", { durationMs: 300 });

    const duringTool = store.snapshot("t1");
    expect(duringTool.phase).toBe("tool");
    expect(duringTool.calls[1].tokPerSec).toBeNull();
    expect(duringTool.decodeTokPerSec).toBeCloseTo(300, 4);
    expect(duringTool.peakTokPerSec).toBeCloseTo(300, 4);
    expect(duringTool.samples.length).toBe(baselineSamples);
  });

  it("skips hidden-reasoning + tool-call settlements when unstreamed reasoning inflates outputTokens", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "reasoning-model" });
    clock.now = 8000;
    store.onDelta("t1", "decode", `{"path":"src/app.ts","content":"${"x".repeat(400)}"}`); // ~108 est tokens
    clock.now = 8400;
    store.onCallCompleted("t1", {
      inputTokens: 2000,
      prefillTokens: 2000,
      outputTokens: 3100, // 3000 hidden reasoning + ~100 tool args
      ttftMs: 8000,
      decodeMs: 400,
      totalMs: 8400,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.calls[0].tokPerSec).toBeNull();
    expect(snap.decodeTokPerSec).toBeNull();
    expect(snap.samples).toHaveLength(0);
  });

  it("skips any settlement with decodeMs < 50ms even when outputTokens <= 32", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 500;
    store.onDelta("t1", "decode", "a".repeat(120)); // 30 est tokens
    clock.now = 540;
    store.onCallCompleted("t1", {
      inputTokens: 500,
      prefillTokens: 500,
      outputTokens: 32,
      ttftMs: 500,
      decodeMs: 40,
      totalMs: 540,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.calls[0].tokPerSec).toBeNull();
    expect(snap.decodeTokPerSec).toBeNull();
    expect(snap.samples).toHaveLength(0);
  });

  it("still settles long-argument tool calls accurately when streamed ratio is within 2.5x", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "HORIZON-DeepSeek" });
    for (let i = 0; i < 16; i += 1) {
      clock.now = 665 + i * 80;
      store.onDelta("t1", "decode", "a".repeat(64)); // 16 est tokens * 16 = 256 est tokens
    }
    clock.now = 1961;
    store.onCallCompleted("t1", {
      inputTokens: 342,
      prefillTokens: 86,
      outputTokens: 382, // 382 / 256 = 1.49x <= 2.5x
      ttftMs: 665,
      decodeMs: 1296,
      totalMs: 1961,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.calls[0].tokPerSec).toBeCloseTo(382 / 1.296, 4);
    expect(snap.decodeTokPerSec).toBeCloseTo(382 / 1.296, 4);
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`
Expected: FAIL on the 3 new guard tests (short tool-call returns ~615 tok/s, hidden-reasoning returns 7750 tok/s, `<50ms` with 32 tokens returns 800 tok/s).

- [ ] **Step 3: Implement `callStreamedTokens` tracking and updated `isBufferedBurstCall` in `desktop/src/lib/inferenceTelemetry.ts`**

1. Add constants after `BURST_LARGE_DELTA_MAX_DECODE_MS`:

```ts
export const BURST_MISMATCH_MIN_OUTPUT_TOKENS = 24;
export const BURST_MISMATCH_MAX_RATIO = 2.5;
```

2. Update `isBufferedBurstCall`:

```ts
function isBufferedBurstCall(
  outputTokens: number | null,
  decodeMs: number,
  callDeltaCount: number,
  callMaxDeltaTokens: number,
  callStreamedTokens: number,
): boolean {
  if (outputTokens == null || !Number.isFinite(outputTokens) || outputTokens <= 0) {
    return false;
  }
  if (!Number.isFinite(decodeMs) || decodeMs <= 0) {
    return false;
  }
  if (decodeMs < BURST_MIN_DECODE_MS) {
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
  if (
    callDeltaCount > 0 &&
    outputTokens >= BURST_MISMATCH_MIN_OUTPUT_TOKENS &&
    callStreamedTokens > 0 &&
    outputTokens / callStreamedTokens > BURST_MISMATCH_MAX_RATIO
  ) {
    return true;
  }
  return false;
}
```

3. Add `callStreamedTokens: number;` to `ThreadState` (initialized to `0` in `createThreadState`), reset it to `0` in `onTurnStarted`, `onTurnCompleted`, `onCallStarted`, and `onCallCompleted`, and accumulate `state.callStreamedTokens += tokens;` inside `onDelta` right after `state.callDeltaCount += 1;`.
4. Pass `state.callStreamedTokens` as the 5th argument to `isBufferedBurstCall` in `onCallCompleted`.

- [ ] **Step 4: Run tests and update any legacy synthetic placeholder deltas in `desktop/src/lib/inferenceTelemetry.test.ts`**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`

If any pre-existing unit tests fail solely because they sent a 1–3 token placeholder delta (like `"normal chunk"`, `"hello"`, `"a"`) before settling `outputTokens: 200` (e.g., lines 568, 657, 686, 734, 772, 952 in `desktop/src/lib/inferenceTelemetry.test.ts`), update those synthetic delta strings to a realistic token count matching their settled `outputTokens` (for example, `"a".repeat(360)` = 90 est tokens for `outputTokens: 200`, keeping ratio `2.22x <= 2.5x`, or split across 2–3 deltas of `"a".repeat(200)`). Do NOT weaken any assertion in those tests.

Re-run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "fix(desktop): reject mismatched and sub-50ms tool-call speed settlements"
```

---

### Task 2: Multi-Frame Live Burst Guard & Session Fallback Isolation

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:155-165`, `desktop/src/lib/inferenceTelemetry.ts:245-327`, `desktop/src/lib/inferenceTelemetry.ts:370-472`, `desktop/src/lib/inferenceTelemetry.ts:570-636`, `desktop/src/lib/inferenceTelemetry.ts:696-713`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Produces (exported constants in `desktop/src/lib/inferenceTelemetry.ts`):
  - `export const LIVE_BURST_WINDOW_MS = 100;`
  - `export const MAX_LIVE_BURST_WINDOW_TOKENS = 256;`
- Internal state added to `ThreadState`:
  - `callLastLiveTokPerSec: number | null;`

- [ ] **Step 1: Write failing tests for multi-frame live bursts and aborted-call fallback isolation**

Add these tests to `desktop/src/lib/inferenceTelemetry.test.ts`:

```ts
  it("excludes multi-frame fragmented bursts (<=128 tok/frame) exceeding 256 tokens within 100ms from liveTokPerSec", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    // 10 frames of 125 est tokens (= 500 ASCII chars each, under single-frame 128 limit)
    // flushed in 90ms (every 10ms).
    for (let i = 0; i < 10; i += 1) {
      clock.now = 100 + i * 10;
      store.onDelta("t1", "decode", "x".repeat(500));
    }
    clock.now = 600; // 500ms after first frame
    const snap = store.snapshot("t1");
    // Without multi-frame guard this would be 1250 / 0.5 = 2500 tok/s;
    // with the 256-token / 100ms guard, at most 250 tokens enter arrivals (<= 500 tok/s).
    expect(snap.liveTokPerSec ?? 0).toBeLessThanOrEqual(500);
  });

  it("does not leak an unsettled live rate into lastDecodeTokPerSec when the call is aborted", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    // First call settles normally at 100 tok/s.
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    clock.now = 100;
    store.onDelta("t1", "text", "a".repeat(320)); // 80 est tokens
    clock.now = 1100;
    store.onCallCompleted("t1", {
      outputTokens: 100,
      decodeMs: 1000,
      ttftMs: 100,
      totalMs: 1100,
      aborted: false,
    });
    expect(store.snapshot("t1").decodeTokPerSec).toBeCloseTo(100, 6);

    // Second call streams at 400 tok/s live, then is aborted before settlement.
    clock.now = 2000;
    store.onCallStarted("t1", { model: "m" });
    clock.now = 2100;
    store.onDelta("t1", "text", "a".repeat(400)); // 100 est tokens
    clock.now = 2600;
    store.onDelta("t1", "text", "a".repeat(400)); // +100 => 200 / 0.5s = 400 tok/s
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(400, 6);

    clock.now = 2700;
    store.onCallCompleted("t1", {
      outputTokens: null,
      decodeMs: 600,
      ttftMs: 100,
      totalMs: 700,
      aborted: true,
    });

    // Must revert to the last authoritative settled rate (100), not the aborted live rate (400).
    expect(store.snapshot("t1").decodeTokPerSec).toBeCloseTo(100, 6);
  });

  it("retains callLastLiveTokPerSec during a mid-call >5s pause without flashing blank", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    clock.now = 100;
    store.onDelta("t1", "text", "a".repeat(80)); // 20 tokens
    clock.now = 600;
    store.onDelta("t1", "text", "a".repeat(80)); // +20 => 40 / 0.5s = 80 tok/s
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(80, 6);

    // Pause > 5s mid-call: liveTokPerSec expires to null, decodeTokPerSec stays 80.
    clock.now = 6000;
    const paused = store.snapshot("t1");
    expect(paused.liveTokPerSec).toBeNull();
    expect(paused.decodeTokPerSec).toBeCloseTo(80, 6);
  });
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`
Expected: FAIL on multi-frame burst (produces 2500 tok/s) and aborted-call leak (returns 400 instead of 100).

- [ ] **Step 3: Implement multi-frame burst check and `callLastLiveTokPerSec` in `desktop/src/lib/inferenceTelemetry.ts`**

1. Export constants:

```ts
export const LIVE_BURST_WINDOW_MS = 100;
export const MAX_LIVE_BURST_WINDOW_TOKENS = 256;
```

2. Add `callLastLiveTokPerSec: number | null;` to `ThreadState` (initialized to `null` in `createThreadState`), reset to `null` in `onTurnStarted`, `onTurnCompleted`, `onCallStarted`, and `onCallCompleted`.
3. In `onDelta`, replace the single-frame burst check with:

```ts
    const burstCutoff = now - LIVE_BURST_WINDOW_MS;
    let recentBurstTokens = 0;
    for (let i = state.arrivals.length - 1; i >= 0; i -= 1) {
      if (state.arrivals[i].ts < burstCutoff) break;
      recentBurstTokens += state.arrivals[i].tokens;
    }
    const isBurstDelta =
      tokens > MAX_LIVE_DELTA_TOKENS ||
      recentBurstTokens + tokens > MAX_LIVE_BURST_WINDOW_TOKENS;
```

4. In `resolveDisplayedLiveRate`, change `state.lastDecodeTokPerSec = raw;` to `state.callLastLiveTokPerSec = raw;`.
5. In `snapshot()`, update `decodeTokPerSec`:

```ts
      decodeTokPerSec:
        liveTokPerSec ??
        state.callLastLiveTokPerSec ??
        turnAvgTokPerSec ??
        state.lastDecodeTokPerSec,
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`
Expected: PASS (including `fast-chip` 2000 tok/s test and all new tests).

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "fix(desktop): guard multi-frame live bursts and isolate unsettled live rate fallback"
```

---

### Task 3: Post-Turn Stray Delta Guard & `callSeq` Scoping

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:122-141`, `desktop/src/lib/inferenceTelemetry.ts:283-327`, `desktop/src/lib/inferenceTelemetry.ts:370-495`, `desktop/src/lib/inferenceTelemetry.ts:574-587`
- Modify: `desktop/src/hooks/notificationRouter.ts:568-592`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`, `desktop/src/hooks/notificationRouter.test.ts`

**Interfaces:**
- Consumes: `n.params.call_seq` on `thread/inference/started`, `thread/inference/decodeDelta`, `thread/inference/completed` in `desktop/src/hooks/notificationRouter.ts`.
- Produces (optional fields on `InferenceTelemetryStore` methods):
  - `CallStartedPayload.callSeq?: number`
  - `CallCompletedPayload.callSeq?: number`
  - `onDelta(threadId: string, channel: WaterfallChannel, text: string, callSeq?: number): void`

- [ ] **Step 1: Write failing tests for post-turn stray deltas and mismatched `callSeq`**

Add to `desktop/src/lib/inferenceTelemetry.test.ts`:

```ts
  it("ignores stray decodeDelta arriving after onTurnCompleted", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m", callSeq: 1 });
    clock.now = 100;
    store.onDelta("t1", "text", "a".repeat(200), 1);
    clock.now = 1100;
    store.onCallCompleted("t1", {
      callSeq: 1,
      outputTokens: 50,
      decodeMs: 1000,
      ttftMs: 100,
      totalMs: 1100,
      aborted: false,
    });
    store.onTurnCompleted("t1");

    clock.now = 1500;
    store.onDelta("t1", "decode", "a".repeat(200), 1);
    clock.now = 2100;
    store.onDelta("t1", "decode", "a".repeat(200), 1);

    const snap = store.snapshot("t1");
    expect(snap.phase).toBe("idle");
    expect(snap.liveTokPerSec).toBeNull();
    expect(snap.decodeTokPerSec).toBeCloseTo(50, 6);
  });

  it("drops out-of-sequence decodeDelta and completed frames when callSeq does not match active call", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m", callSeq: 2 });
    clock.now = 100;
    // Late delta from callSeq 1 must be ignored.
    store.onDelta("t1", "decode", '{"stale":true}', 1);
    expect(store.snapshot("t1").phase).toBe("prefill");
    expect(store.snapshot("t1").waterfall).toHaveLength(0);

    // Late completion from callSeq 1 must not close callSeq 2.
    store.onCallCompleted("t1", {
      callSeq: 1,
      outputTokens: 500,
      decodeMs: 500,
      ttftMs: 100,
      totalMs: 600,
      aborted: false,
    });
    expect(store.snapshot("t1").calls).toHaveLength(0);

    // Matching callSeq 2 works normally.
    clock.now = 200;
    store.onDelta("t1", "decode", "a".repeat(200), 2);
    expect(store.snapshot("t1").phase).toBe("decode");
  });
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`
Expected: FAIL on both new tests (`phase` flips back to `"decode"` after `onTurnCompleted`; stale `callSeq: 1` is accepted).

- [ ] **Step 3: Implement `onTurnCompleted` guard and `callSeq` scoping**

1. In `desktop/src/lib/inferenceTelemetry.ts`:
   - Add `callSeq?: number;` to `CallStartedPayload` and `CallCompletedPayload`.
   - Add `activeCallSeq: number | null;` to `ThreadState` (init `null`).
   - In `onTurnStarted`: set `state.activeCallSeq = null;`.
   - In `onTurnCompleted`: set `state.callCompleted = true;` (instead of `false`) and `state.activeCallSeq = null;`.
   - In `onCallStarted`: set `state.activeCallSeq = payload.callSeq ?? null;`.
   - In `onDelta(threadId, channel, text, callSeq?: number)`: right after `if (state.callCompleted) return;`, add:
     ```ts
     if (callSeq != null && state.activeCallSeq != null && callSeq !== state.activeCallSeq) {
       return;
     }
     ```
   - In `onCallCompleted`: right after `const state = this.ensure(threadId);`, add:
     ```ts
     if (
       payload.callSeq != null &&
       state.activeCallSeq != null &&
       payload.callSeq !== state.activeCallSeq
     ) {
       return;
     }
     ```
     and at the end of `onCallCompleted`, set `state.activeCallSeq = null;`.
2. In `desktop/src/hooks/notificationRouter.ts` (lines 569-592):
   - Forward `callSeq: n.params.call_seq` in `onCallStarted`, `onDelta(n.params.thread_id, "decode", n.params.text, n.params.call_seq)`, and `onCallCompleted`.

- [ ] **Step 4: Run telemetry & router tests**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts src/hooks/notificationRouter.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/hooks/notificationRouter.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "fix(desktop): ignore post-turn stray deltas and mismatched callSeq frames"
```

---

### Task 4: Full Desktop Verification

**Files:**
- Verify only (no code edits unless typecheck/tests surface an issue).

- [ ] **Step 1: Run desktop typecheck and full test suite**

Run: `cd desktop && npm run typecheck && npm test`
Expected: Exit 0, zero TypeScript errors, all desktop Vitest suites green.
