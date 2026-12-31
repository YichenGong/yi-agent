# Inference Decoding Speed 5s Moving Average Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Upgrade `InferenceTelemetryStore`'s live decoding speed from a fixed 1-second window to a 5-second sliding window moving average with an adaptive denominator for `< 5s` windows, a `500ms` warmup guard, and 1-second display refresh cadence.

**Architecture:** All changes are localized to `desktop/src/lib/inferenceTelemetry.ts` and its unit test suite `desktop/src/lib/inferenceTelemetry.test.ts`. We track `decodeStartedAt` per thread (first valid non-burst delta of the active call), compute `windowMs = Math.min(now - decodeStartedAt, LIVE_WINDOW_MS)` once `elapsed >= MIN_LIVE_WINDOW_MS`, skip waveform sampling while live rate is `null` during warmup, and keep the existing 1-second display throttle and authoritative completion settlement untouched.

**Tech Stack:** TypeScript, Vitest (`desktop/package.json`), `tsc --noEmit`.

## Global Constraints

- Scope: universal live decoding speed in `desktop/src/lib/inferenceTelemetry.ts`; do NOT gate on `ces_demo_enabled` and do NOT add `/metrics` HTTP polling.
- Exact window constants: `LIVE_WINDOW_MS = 5000`, `MIN_LIVE_WINDOW_MS = 500`, `LIVE_RATE_REFRESH_INTERVAL_MS = 1000`, `SAMPLE_INTERVAL_MS = 500`, `MAX_LIVE_DELTA_TOKENS = 128`.
- Do NOT modify `onCallCompleted` authoritative usage settlement, token estimation heuristics (`0.25` ASCII / `0.67` non-ASCII), UI components (`InferencePanel.tsx`, `MainLayout.tsx`), or Rust crates.
- Pure frontend TypeScript change: verify with `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts` and `cd desktop && npx tsc --noEmit`.

---

### Task 1: Implement 5-second adaptive moving average in `InferenceTelemetryStore`

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:152-165,240-325,360-465,555-580,665-720,790-810`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: existing `InferenceTelemetryStore` public API (`onTurnStarted`, `onTurnCompleted`, `onCallStarted`, `onDelta`, `onCallCompleted`, `snapshot`).
- Produces:
  - Updated export `LIVE_WINDOW_MS = 5000`
  - New export `MIN_LIVE_WINDOW_MS = 500`
  - Unchanged export `LIVE_RATE_REFRESH_INTERVAL_MS = 1000`
  - `ThreadTelemetrySnapshot.liveTokPerSec`: `null` during `< 500ms` warmup or `> 5000ms` inactivity; `tokens / (Math.min(elapsedMs, 5000) / 1000)` otherwise, refreshed every `1000ms` after the first valid sample.

- [ ] **Step 1: Update existing window/throttle tests and add failing tests for 5s adaptive window & 500ms warmup**

In `desktop/src/lib/inferenceTelemetry.test.ts`:
1. Import `LIVE_WINDOW_MS` and `MIN_LIVE_WINDOW_MS` from `./inferenceTelemetry`.
2. Update the existing test `"estimates live tok/s over a 1000ms sliding window and moves prefill -> decode"` (lines 21–40) to test the 500ms warmup, adaptive `< 5s` window, and 5000ms expiry:

```ts
  it("estimates live tok/s over a 5000ms adaptive sliding window and moves prefill -> decode", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    expect(LIVE_WINDOW_MS).toBe(5000);
    expect(MIN_LIVE_WINDOW_MS).toBe(500);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "gpt-test" });
    expect(store.snapshot("t1").phase).toBe("prefill");
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();
    expect(store.snapshot("t1").model).toBe("gpt-test");

    // t=0: first delta flips phase to decode, but < 500ms warmup keeps liveTokPerSec null
    // and does not push a bogus 0-rate sample to the waveform.
    store.onDelta("t1", "decode", "x".repeat(40)); // 10 tokens
    let snap = store.snapshot("t1");
    expect(snap.phase).toBe("decode");
    expect(snap.liveTokPerSec).toBeNull();
    expect(snap.samples).toHaveLength(0);

    // t=499ms: still in warmup (< 500ms).
    clock.now = 499;
    store.onDelta("t1", "decode", "x".repeat(40)); // +10 => 20 tokens
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    // t=500ms: reaches warmup; effective window = 0.5s => 20 / 0.5 = 40 tok/s.
    clock.now = 500;
    snap = store.snapshot("t1");
    expect(snap.liveTokPerSec).toBeCloseTo(40, 6);

    // Nothing arrived for >5000ms after last arrival (t=499) => window expired => null.
    clock.now = 5500;
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();
  });
```

3. Update the `"InferenceTelemetryStore live rate 1s throttle"` suite (lines 396–525) to match the 500ms warmup, adaptive `< 5s` denominator, 5s cap, and 1s refresh cadence:

```ts
describe("InferenceTelemetryStore live rate 1s throttle", () => {
  it("shows the first live rate at 500ms warmup, holds steady for 1000ms, uses adaptive <5s window, and caps at 5s", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });

    // t=0: 40 ASCII chars => 10 tokens (in warmup, null).
    store.onDelta("t1", "decode", "a".repeat(40));
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    // t=500ms: +40 ASCII chars => 20 tokens / 0.5s = 40 tok/s (shown immediately).
    clock.now = 500;
    store.onDelta("t1", "decode", "b".repeat(40));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(40, 6);

    // t=1000ms (only 500ms since last display refresh): still held at 40 tok/s.
    clock.now = 1000;
    store.onDelta("t1", "decode", "c".repeat(120)); // +30 => 50 tokens total
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(40, 6);

    // t=1500ms (1000ms since 500ms refresh): refreshes with adaptive 1.5s window.
    // Total tokens = 10 + 10 + 30 + 40 = 90 tokens / 1.5s = 60 tok/s.
    clock.now = 1500;
    store.onDelta("t1", "decode", "d".repeat(160)); // +40 => 90 tokens total
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(60, 6);

    // t=6000ms: elapsed = 6s >= 5s, window capped at 5s.
    // Arrivals in (1000, 6000]: t=1500 (40 tok) + t=6000 (60 tok) = 100 tokens / 5.0s = 20 tok/s.
    // (t=0, t=500, t=1000 are <= 1000 and pruned.)
    clock.now = 6000;
    store.onDelta("t1", "decode", "e".repeat(240)); // +60 tokens
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(20, 6);
  });

  it("clears displayed live rate immediately when the 5000ms window expires", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a".repeat(40)); // 10 tokens at t=0
    clock.now = 500;
    store.onDelta("t1", "decode", "a".repeat(40)); // 10 tokens at t=500 => 20 / 0.5 = 40
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(40, 6);

    // t=5500 (5000ms after last arrival at t=500): boundary still valid (5500 - 500 === 5000).
    // t=5501 (> 5000ms with no delta): clears liveTokPerSec immediately.
    clock.now = 5501;
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    // Next delta after expiry shows immediately with full 5s window (elapsed > 5000ms).
    clock.now = 6000;
    store.onDelta("t1", "decode", "b".repeat(200)); // 50 tokens / 5.0s = 10 tok/s
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(10, 6);
  });

  it("clears liveTokPerSec immediately on onCallCompleted so settled turnAvg takes over", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a".repeat(40));
    clock.now = 500;
    store.onDelta("t1", "decode", "a".repeat(40));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(40, 6);

    // Complete call 200ms later: liveTokPerSec must clear immediately (no stale 40 tok/s).
    clock.now = 700;
    store.onCallCompleted("t1", {
      outputTokens: 300,
      decodeMs: 1500,
      ttftMs: 100,
      totalMs: 1600,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.liveTokPerSec).toBeNull();
    expect(snap.turnAvgTokPerSec).toBeCloseTo(200, 6);
  });

  it("resets decodeStartedAt and throttle timestamp on onCallStarted so a new call warms up cleanly", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a".repeat(40));
    clock.now = 500;
    store.onDelta("t1", "decode", "a".repeat(40));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(40, 6);

    clock.now = 700;
    store.onCallStarted("t1", { model: "m" });
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    // First delta of new call starts a fresh 500ms warmup (not inheriting t=0).
    clock.now = 750;
    store.onDelta("t1", "decode", "b".repeat(80)); // 20 tokens
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    clock.now = 1250; // 500ms into new call's decode
    store.onDelta("t1", "decode", "b".repeat(80)); // +20 => 40 tokens / 0.5s = 80 tok/s
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(80, 6);
  });
```

4. Add a dedicated test for short calls (`< 500ms`) settling via authoritative usage without pushing a 0-rate warmup sample, and a test verifying a burst delta does not start `decodeStartedAt`:

```ts
  it("settles short calls (<500ms) cleanly via authoritative usage without warmup spike or zero waveform sample", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    // Prefill takes 1000ms (> SAMPLE_INTERVAL_MS), then decode finishes in 200ms.
    clock.now = 1000;
    store.onDelta("t1", "text", "hi");
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();
    expect(store.snapshot("t1").samples).toHaveLength(0);

    clock.now = 1200;
    store.onCallCompleted("t1", {
      outputTokens: 10,
      decodeMs: 200,
      ttftMs: 1000,
      totalMs: 1200,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.liveTokPerSec).toBeNull();
    expect(snap.turnAvgTokPerSec).toBeCloseTo(50, 6);
    expect(snap.decodeTokPerSec).toBeCloseTo(50, 6);
    expect(snap.samples).toHaveLength(1);
    expect(snap.samples[0].tokPerSec).toBeCloseTo(50, 6);
    expect(snap.samples[0].settled).toBe(true);
  });

  it("does not anchor decodeStartedAt on an excluded oversized burst delta", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    clock.now = 100;
    // Burst delta (> 128 est tokens) is excluded from arrivals and must not set decodeStartedAt.
    store.onDelta("t1", "decode", "a".repeat(600));
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    // First normal delta at t=1000 starts the 500ms warmup at t=1000 (not t=100).
    clock.now = 1000;
    store.onDelta("t1", "decode", "b".repeat(40)); // 10 tokens
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    clock.now = 1500;
    store.onDelta("t1", "decode", "b".repeat(40)); // +10 => 20 tokens / 0.5s = 40 tok/s
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(40, 6);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts`
Expected: FAIL because `LIVE_WINDOW_MS` is still `1000`, `MIN_LIVE_WINDOW_MS` is not exported, and `computeLiveRate` divides by fixed `1.0s` without warmup.

- [ ] **Step 3: Implement the 5-second adaptive moving average in `desktop/src/lib/inferenceTelemetry.ts`**

Apply the following focused edits to `desktop/src/lib/inferenceTelemetry.ts`:

1. Update constants around lines 155–158:
```ts
export const LIVE_WINDOW_MS = 5000;
export const MIN_LIVE_WINDOW_MS = 500;
export const LIVE_RATE_REFRESH_INTERVAL_MS = 1000;
export const SAMPLE_INTERVAL_MS = 500;
```

2. Add `decodeStartedAt: number | null;` to `ThreadState` (near `arrivals: Arrival[];`) and initialize `decodeStartedAt: null,` in `createThreadState`.

3. Reset `state.decodeStartedAt = null;` alongside `state.arrivals = [];` in:
   - `onTurnStarted`
   - `onTurnCompleted`
   - `onCallStarted`
   - `onCallCompleted`

4. In `onDelta`, when `!isBurstDelta`:
```ts
    const isBurstDelta = tokens > MAX_LIVE_DELTA_TOKENS;
    if (!isBurstDelta) {
      if (state.decodeStartedAt === null) {
        state.decodeStartedAt = now;
      }
      state.arrivals.push({ ts: now, tokens });
    }
```

5. Update `computeLiveRate`:
```ts
  private computeLiveRate(state: ThreadState, now: number): number | null {
    if (state.arrivals.length === 0 || state.decodeStartedAt === null) return null;
    const last = state.arrivals[state.arrivals.length - 1];
    if (now - last.ts > LIVE_WINDOW_MS) return null;
    const elapsedMs = now - state.decodeStartedAt;
    if (elapsedMs < MIN_LIVE_WINDOW_MS) return null;
    const windowMs = Math.min(elapsedMs, LIVE_WINDOW_MS);
    let tokens = 0;
    for (const arrival of state.arrivals) tokens += arrival.tokens;
    const rate = tokens / (windowMs / 1000);
    return Number.isFinite(rate) ? rate : null;
  }
```

6. Update `pushSampleIfDue` so warmup (`null`) does not write a bogus `0` point or advance `lastSampleTs`:
```ts
  private pushSampleIfDue(state: ThreadState, now: number, settled: boolean): void {
    if (now - state.lastSampleTs < SAMPLE_INTERVAL_MS) return;
    const live = this.computeLiveRate(state, now);
    if (live == null) return;
    this.pushSample(state, now, live, settled);
  }
```

- [ ] **Step 4: Run tests and TypeScript typecheck to verify everything passes**

Run: `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts && npx tsc --noEmit`
Expected: All tests in `src/lib/inferenceTelemetry.test.ts` PASS and `tsc --noEmit` exits 0 with no errors.

- [ ] **Step 5: Run full desktop test suite to verify no regressions**

Run: `cd desktop && npm test`
Expected: All desktop Vitest tests PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "feat(desktop): use 5s adaptive moving average for live decode speed"
```
