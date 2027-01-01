import { describe, expect, it, vi } from "vitest";
import {
  EMPTY_INFERENCE_SNAPSHOT,
  INFERENCE_TELEMETRY_KEY,
  LIVE_WINDOW_MS,
  MIN_LIVE_WINDOW_MS,
  InferenceTelemetryStore,
  inferenceTelemetryFromSettings,
  parseInferenceTelemetry,
  writeInferenceTelemetry,
} from "./inferenceTelemetry";

function makeStore(clock: { now: number }) {
  const store = new InferenceTelemetryStore({
    now: () => clock.now,
    scheduleFrame: (cb) => cb(),
    // no-op; notification count observed via subscribe below
  });
  return { store, clock };
}

describe("InferenceTelemetryStore", () => {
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

  it("locks exact turnAvg and peak from onCallCompleted, unaffected by tool time", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    clock.now = 10;
    // 360 ASCII chars = 90 est tokens: the 200 reported outputTokens must be
    // backed by a realistic streamed volume (200 / 90 = 2.22x <= 2.5x guard).
    store.onDelta("t1", "text", "y".repeat(360));
    clock.now = 1100;
    store.onCallCompleted("t1", {
      outputTokens: 200,
      decodeMs: 1000,
      ttftMs: 250,
      totalMs: 1500,
      aborted: false,
    });

    let snap = store.snapshot("t1");
    expect(snap.turnAvgTokPerSec).toBeCloseTo(200, 6);
    expect(snap.peakTokPerSec).toBeCloseTo(200, 6);
    expect(snap.lastTtftMs).toBe(250);
    expect(snap.lastOutputTokens).toBe(200);
    expect(snap.prefillMs).toBe(250);
    expect(snap.decodeMs).toBe(1000);
    expect(snap.calls).toHaveLength(1);
    expect(snap.calls[0].tokPerSec).toBeCloseTo(200, 6);

    // The settlement sample must carry the exact rate, not an un-pruned live one.
    const settled = snap.samples[snap.samples.length - 1];
    expect(settled.settled).toBe(true);
    expect(settled.tokPerSec).toBe(200);

    store.onToolTiming("t1", { durationMs: 5000 });
    snap = store.snapshot("t1");
    expect(snap.phase).toBe("tool");
    expect(snap.toolMs).toBe(5000);
    expect(snap.turnAvgTokPerSec).toBeCloseTo(200, 6);
    expect(snap.peakTokPerSec).toBeCloseTo(200, 6);
  });

  it("marks outputTokens === null as estimated with a null rate", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: null,
      decodeMs: 800,
      ttftMs: 100,
      totalMs: 900,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.lastEstimated).toBe(true);
    expect(snap.calls[0].estimated).toBe(true);
    expect(snap.calls[0].tokPerSec).toBeNull();
    expect(snap.peakTokPerSec).toBeNull();
  });

  it("never divides by zero: decodeMs 0 or outputTokens 0 yields null, not Infinity/NaN", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: 100,
      decodeMs: 0,
      ttftMs: 10,
      totalMs: 10,
      aborted: false,
    });
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: 0,
      decodeMs: 500,
      ttftMs: 10,
      totalMs: 510,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    for (const call of snap.calls) {
      expect(call.tokPerSec).toBeNull();
      expect(Number.isNaN(call.tokPerSec as unknown as number)).toBe(false);
      expect(call.tokPerSec).not.toBe(Infinity);
    }
    for (const sample of snap.samples) {
      expect(Number.isFinite(sample.tokPerSec)).toBe(true);
    }
    expect(snap.peakTokPerSec).toBeNull();
    expect(snap.turnAvgTokPerSec).toBeNull();
  });

  it("excludes aborted calls from turnAvg and prefill/decode sums but keeps them in calls", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: 200,
      decodeMs: 1000,
      ttftMs: 300,
      totalMs: 1300,
      aborted: false,
    });
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: 500,
      decodeMs: 2000,
      ttftMs: 700,
      totalMs: 2700,
      aborted: true,
    });

    const snap = store.snapshot("t1");
    expect(snap.turnAvgTokPerSec).toBeCloseTo(200, 6);
    expect(snap.prefillMs).toBe(300);
    expect(snap.decodeMs).toBe(1000);
    expect(snap.calls).toHaveLength(2);
    expect(snap.calls[1].aborted).toBe(true);
    expect(snap.calls[1].tokPerSec).toBeNull();
  });

  it("an aborted call never overwrites the TTFT settled by a previous valid call", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: 200,
      decodeMs: 1000,
      ttftMs: 300,
      totalMs: 1300,
      aborted: false,
    });
    expect(store.snapshot("t1").lastTtftMs).toBe(300);

    // 被中断的调用回报了局部等待时间，但它不是这次 Prefill 的完整首字耗时。
    store.onCallStarted("t1", { model: "m" });
    store.onCallCompleted("t1", {
      outputTokens: null,
      decodeMs: 0,
      ttftMs: 40,
      totalMs: 40,
      aborted: true,
    });

    // 保留上一次有效结算的 TTFT，不被中断调用的局部等待时间盖掉。
    expect(store.snapshot("t1").lastTtftMs).toBe(300);
  });

  it("enforces bounded buffers: 120 waterfall lines, 16 KiB, 60 samples, 50 calls", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    // 120-line cap (50-char ASCII lines => well under 16 KiB).
    store.onTurnStarted("lines");
    for (let i = 0; i < 200; i += 1) {
      store.onDelta("lines", "decode", "z".repeat(50) + "\\n");
    }
    let snap = store.snapshot("lines");
    expect(snap.waterfall.length).toBeLessThanOrEqual(120);
    expect(snap.waterfall.length).toBe(120);

    // 16 KiB byte cap with 1000-char lines.
    store.onTurnStarted("bytes");
    for (let i = 0; i < 200; i += 1) {
      store.onDelta("bytes", "decode", "z".repeat(1000) + "\\n");
    }
    snap = store.snapshot("bytes");
    const bytes = snap.waterfall.reduce(
      (sum, line) => sum + new TextEncoder().encode(line.text).length,
      0,
    );
    expect(snap.waterfall.length).toBeLessThanOrEqual(120);
    expect(bytes).toBeLessThanOrEqual(16 * 1024);

    // 60-sample cap: advance the clock 500ms per delta.
    store.onTurnStarted("samples");
    store.onCallStarted("samples", { model: "m" });
    for (let i = 0; i < 100; i += 1) {
      clock.now += 500;
      store.onDelta("samples", "text", "hello");
    }
    snap = store.snapshot("samples");
    expect(snap.samples.length).toBeLessThanOrEqual(60);
    expect(snap.samples.length).toBe(60);
    for (const s of snap.samples) expect(Number.isFinite(s.tokPerSec)).toBe(true);

    // 50-call cap.
    store.onTurnStarted("calls");
    for (let i = 0; i < 60; i += 1) {
      store.onCallStarted("calls", { model: "m" });
      store.onCallCompleted("calls", {
        outputTokens: 10,
        decodeMs: 1000,
        ttftMs: 10,
        totalMs: 1010,
        aborted: false,
      });
    }
    snap = store.snapshot("calls");
    expect(snap.calls.length).toBeLessThanOrEqual(50);
    expect(snap.calls.length).toBe(50);
    expect(snap.calls[snap.calls.length - 1].callSeq).toBe(60);
  });

  it("clearAll drops every thread and notifies subscribers; unsubscribe stops delivery", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("a");
    store.onDelta("a", "text", "hello");
    store.onTurnStarted("b");
    store.onDelta("b", "text", "world");

    let count = 0;
    const unsubscribe = store.subscribe(() => {
      count += 1;
    });

    store.clearAll();
    expect(count).toBe(1);

    const snap = store.snapshot("a");
    expect(snap.phase).toBe("idle");
    expect(snap.waterfall).toHaveLength(0);
    expect(snap.samples).toHaveLength(0);
    expect(snap.model).toBeNull();

    const missing = store.snapshot("never-existed");
    expect(missing.phase).toBe("idle");
    expect(missing.waterfall).toHaveLength(0);
    expect(missing.calls).toHaveLength(0);
    expect(missing.prefillMs).toBe(0);
    expect(missing.decodeMs).toBe(0);
    expect(missing.toolMs).toBe(0);
    expect(missing.liveTokPerSec).toBeNull();
    expect(missing.turnAvgTokPerSec).toBeNull();
    expect(missing.peakTokPerSec).toBeNull();

    unsubscribe();
    store.clearAll();
    expect(count).toBe(1);
  });

  it("joins mid-line decode chunks into one waterfall line", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "const ");
    store.onDelta("t1", "decode", "x = 1;");

    const lines = store.snapshot("t1").waterfall;
    expect(lines).toHaveLength(1);
    expect(lines[0].channel).toBe("decode");
    expect(lines[0].text).toBe("const x = 1;");
  });

  it("closes a waterfall line when a chunk ends with a newline", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "foo\\n");
    store.onDelta("t1", "decode", "bar");

    const texts = store.snapshot("t1").waterfall.map((line) => line.text);
    expect(texts).toEqual(["foo", "bar"]);
  });

  it("keeps interleaved decode and text channels on their own lines", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "const ");
    store.onDelta("t1", "text", "hello ");
    store.onDelta("t1", "decode", "x = 1;");
    store.onDelta("t1", "text", "world");

    const lines = store.snapshot("t1").waterfall;
    expect(lines.map((line) => [line.channel, line.text])).toEqual([
      ["decode", "const x = 1;"],
      ["text", "hello world"],
    ]);
  });

  it("decodes escape sequences on the decode channel but forwards reasoning verbatim", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a\\nb");
    store.onDelta("t1", "reasoning", "raw\\n");

    const snap = store.snapshot("t1");
    const texts = snap.waterfall.map((line) => line.text);
    expect(texts).toContain("a");
    expect(texts).toContain("b");
    expect(snap.waterfall.some((line) => line.channel === "reasoning" && line.text === "raw\\n")).toBe(
      true,
    );
    expect(snap.waterfall.some((line) => line.channel === "decode" && line.text.includes("\\n"))).toBe(
      false,
    );
  });
});

describe("EMPTY_INFERENCE_SNAPSHOT", () => {
  it("is deeply frozen so no caller can dirty the shared empty state", () => {
    // 浅冻结只护住对象自身属性；三个数组若可写，任何调用方 `push` 一次就会把
    // 这份共享常量改脏，之后所有「还没有数据」的会话都读到脏数组。
    expect(Object.isFrozen(EMPTY_INFERENCE_SNAPSHOT)).toBe(true);
    expect(Object.isFrozen(EMPTY_INFERENCE_SNAPSHOT.samples)).toBe(true);
    expect(Object.isFrozen(EMPTY_INFERENCE_SNAPSHOT.calls)).toBe(true);
    expect(Object.isFrozen(EMPTY_INFERENCE_SNAPSHOT.waterfall)).toBe(true);
    expect(() => {
      (EMPTY_INFERENCE_SNAPSHOT.samples as unknown as unknown[]).push({});
    }).toThrow();
  });
});

describe("InferenceTelemetryStore snapshot immutability", () => {
  it("keeps an already-emitted snapshot frozen when a trailing line grows", () => {
    // 回归：`snapshot()` 只 `slice()` 浅拷贝数组，元素仍是同一对象引用。
    // 若未闭合行被原地 `text += chunk`，先前发出的快照会跟着变——UI 上一帧
    // 已经渲染的内容会被后面到的 chunk 改写。
    const store = new InferenceTelemetryStore();
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "text", "abc");

    const earlier = store.snapshot("t1");
    const earlierText = earlier.waterfall[0].text;

    store.onDelta("t1", "text", "def");

    expect(earlier.waterfall[0].text).toBe(earlierText);
    expect(earlier.waterfall[0].text).toBe("abc");
    expect(store.snapshot("t1").waterfall[0].text).toBe("abcdef");
  });
});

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

    // Two more realistic frames so the settled 300 outputTokens is backed by
    // ~160 streamed est tokens (300 / 160 = 1.88x <= 2.5x settlement guard).
    clock.now = 600;
    store.onDelta("t1", "decode", "a".repeat(280)); // 70 est tokens
    store.onDelta("t1", "decode", "a".repeat(280)); // 70 est tokens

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

  it("ignores stray onDelta calls after onCallCompleted until the next onCallStarted", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 400 });
    clock.now = 100;
    store.onDelta("t1", "text", "hello");
    clock.now = 600;
    store.onCallCompleted("t1", {
      inputTokens: 400,
      outputTokens: 100,
      ttftMs: 100,
      decodeMs: 500,
      totalMs: 600,
      aborted: false,
    });
    const afterComplete = store.snapshot("t1");
    const samplesBefore = afterComplete.samples.length;
    const waterfallBefore = afterComplete.waterfall.length;

    // Simulate tool output or stray delta arriving during tool phase before next LLM call.
    clock.now = 800;
    store.onDelta("t1", "text", "cargo build output line\n".repeat(20));
    const duringTool = store.snapshot("t1");
    expect(duringTool.liveTokPerSec).toBeNull();
    expect(duringTool.samples.length).toBe(samplesBefore);
    expect(duringTool.waterfall.length).toBe(waterfallBefore);

    // Next LLM call resumes accepting deltas normally.
    clock.now = 1000;
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 500 });
    clock.now = 1100;
    store.onDelta("t1", "text", "next reply");
    const nextCall = store.snapshot("t1");
    expect(nextCall.phase).toBe("decode");
    expect(nextCall.waterfall.length).toBeGreaterThan(waterfallBefore);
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

  it("excludes oversized single-frame burst deltas from liveTokPerSec and samples while keeping waterfall output", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 100;
    store.onDelta("t1", "text", "normal reply");
    // Plus a realistic frame: 400 ASCII chars = 100 est tokens, so the 200
    // reported outputTokens stays within 2.5x of what was actually streamed.
    clock.now = 300;
    store.onDelta("t1", "text", "a".repeat(400));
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

    // Open a fresh turn and record a tool timing so `applyPendingTurnReset` zeroes
    // this turn's accumulators: without that, `turnAvgTokPerSec` (100, carried from
    // the settled call) would mask the leaked live rate in the assertion below and
    // the fixture could not observe the leak at all.
    store.onTurnStarted("t1");
    store.onToolTiming("t1", { durationMs: 500 });
    expect(store.snapshot("t1").turnAvgTokPerSec).toBeNull();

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
});

describe("InferenceTelemetryStore prefill/decode speeds and per-thread retention", () => {
  it("waits for authoritative completion usage before updating prefillTokPerSec and uses prefillTokens", () => {
    let now = 1000;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 1000 });
    expect(store.snapshot("t1").prefillTokPerSec).toBeNull();

    now = 1250; // First delta: record TTFT preview, but do not estimate prefillTokPerSec from prefillEst.
    // 360 ASCII chars = 90 est tokens, so the 200 reported outputTokens below stays
    // within 2.5x of the actually streamed volume (200 / 90 = 2.22x).
    store.onDelta("t1", "text", "a".repeat(360));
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

  it("falls back to inputTokens when legacy backend omits prefillTokens", () => {
    let now = 0;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 9000 });
    now = 500;
    store.onCallCompleted("t1", {
      inputTokens: 1200,
      outputTokens: 100,
      ttftMs: 300, // legacy fallback: 1200 / 0.3s = 4000 tok/s (not 9000 / 0.3s)
      decodeMs: 500,
      totalMs: 800,
      aborted: false,
    });
    expect(store.snapshot("t1").prefillTokPerSec).toBeCloseTo(4000, 1);
  });

  it("retains last measured prefill/decode speeds within the same thread across turns and resets turn sums on new settlement", () => {
    let now = 0;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 800 });
    now = 200;
    // 280 ASCII chars = 70 est tokens: the settled 150 outputTokens is backed by a
    // realistic streamed volume (150 / 70 = 2.14x <= 2.5x settlement guard).
    store.onDelta("t1", "text", "a".repeat(280));
    now = 1200;
    store.onCallCompleted("t1", {
      inputTokens: 800,
      outputTokens: 150,
      ttftMs: 200,
      decodeMs: 1000,
      totalMs: 1200,
      aborted: false,
    });
    store.onTurnCompleted("t1");

    // Start turn 2: previous readings stay visible, no reset to null.
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 600 });
    const waiting = store.snapshot("t1");
    expect(waiting.prefillTokPerSec).toBeCloseTo(4000, 1);
    expect(waiting.decodeTokPerSec).toBeCloseTo(150, 1);
    expect(waiting.lastTtftMs).toBe(200);
    expect(waiting.lastOutputTokens).toBe(150);
    expect(waiting.prefillMs).toBe(200);
    expect(waiting.decodeMs).toBe(1000);
    expect(waiting.model).toBe("claude-x");

    // Another unmeasured thread stays empty (no cross-thread leakage).
    const other = store.snapshot("t2");
    expect(other.prefillTokPerSec).toBeNull();
    expect(other.decodeTokPerSec).toBeNull();

    // Turn 2 settles: turn sums reflect only turn 2, not turn 1 + turn 2.
    now = 2000;
    store.onCallCompleted("t1", {
      inputTokens: 600,
      outputTokens: 300,
      ttftMs: 150,
      decodeMs: 1000,
      totalMs: 1150,
      aborted: false,
    });
    const turn2 = store.snapshot("t1");
    expect(turn2.prefillTokPerSec).toBeCloseTo(4000, 1);
    expect(turn2.decodeTokPerSec).toBeCloseTo(300, 1);
    expect(turn2.prefillMs).toBe(150);
    expect(turn2.decodeMs).toBe(1000);
    expect(turn2.turnAvgTokPerSec).toBeCloseTo(300, 1);
  });

  it("does not clear previous valid speeds on an aborted call", () => {
    let now = 0;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 500 });
    now = 100;
    store.onCallCompleted("t1", {
      inputTokens: 500,
      outputTokens: 100,
      ttftMs: 100,
      decodeMs: 500,
      totalMs: 600,
      aborted: false,
    });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 500 });
    now = 200;
    store.onCallCompleted("t1", {
      inputTokens: null,
      outputTokens: null,
      ttftMs: null,
      decodeMs: 0,
      totalMs: 100,
      aborted: true,
    });

    const snap = store.snapshot("t1");
    expect(snap.prefillTokPerSec).toBeCloseTo(5000, 1);
    expect(snap.decodeTokPerSec).toBeCloseTo(200, 1);
    expect(snap.lastTtftMs).toBe(100);
    expect(snap.lastOutputTokens).toBe(100);
  });

  it("resets turn accumulators on the first tool timing of a new turn and keeps prior speeds", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m", prefillEst: 400 });
    clock.now = 100;
    // 360 ASCII chars = 90 est tokens, so the 200 reported outputTokens is backed by
    // a realistic streamed volume (200 / 90 = 2.22x <= 2.5x settlement guard).
    store.onDelta("t1", "text", "a".repeat(360));
    clock.now = 1100;
    store.onCallCompleted("t1", {
      inputTokens: 400,
      outputTokens: 200,
      ttftMs: 100,
      decodeMs: 1000,
      totalMs: 1100,
      aborted: false,
    });
    store.onTurnCompleted("t1");
    expect(store.snapshot("t1").toolMs).toBe(0);

    // New turn: retention until the first metric write of the turn.
    store.onTurnStarted("t1");
    store.onToolTiming("t1", { durationMs: 500 });
    let snap = store.snapshot("t1");
    expect(snap.toolMs).toBe(500);
    expect(snap.prefillMs).toBe(0);
    expect(snap.decodeMs).toBe(0);
    expect(snap.turnAvgTokPerSec).toBeNull();
    expect(snap.peakTokPerSec).toBeNull();
    expect(snap.prefillTokPerSec).toBeCloseTo(4000, 1);

    // Later tool timings in the same turn accumulate; no second reset.
    store.onToolTiming("t1", { durationMs: 300 });
    snap = store.snapshot("t1");
    expect(snap.toolMs).toBe(800);
  });

  it("keeps measured speeds through a turn start and settles the first new call cleanly", () => {
    const clock = { now: 0 };
    const store = makeStore(clock).store;

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m", prefillEst: 200 });
    clock.now = 100;
    // 200 ASCII chars = 50 est tokens, so the 100 reported outputTokens is backed by
    // a realistic streamed volume (100 / 50 = 2.0x <= 2.5x settlement guard).
    store.onDelta("t1", "text", "a".repeat(200));
    clock.now = 600;
    store.onCallCompleted("t1", {
      inputTokens: 200,
      outputTokens: 100,
      ttftMs: 100,
      decodeMs: 500,
      totalMs: 600,
      aborted: false,
    });
    store.onTurnCompleted("t1");

    store.onTurnStarted("t1");
    // An aborted first call must not trigger the deferred turn reset.
    store.onCallStarted("t1", { model: "m", prefillEst: 200 });
    clock.now = 700;
    store.onCallCompleted("t1", {
      inputTokens: null,
      outputTokens: null,
      ttftMs: null,
      decodeMs: 0,
      totalMs: 100,
      aborted: true,
    });
    let snap = store.snapshot("t1");
    expect(snap.prefillMs).toBe(100);
    expect(snap.decodeMs).toBe(500);
    expect(snap.prefillTokPerSec).toBeCloseTo(2000, 1);

    // First non-aborted call of the turn resets the sums, then records its own.
    store.onCallStarted("t1", { model: "m", prefillEst: 200 });
    clock.now = 900;
    store.onCallCompleted("t1", {
      inputTokens: 200,
      outputTokens: 100,
      ttftMs: 200,
      decodeMs: 500,
      totalMs: 700,
      aborted: false,
    });
    snap = store.snapshot("t1");
    expect(snap.prefillMs).toBe(200);
    expect(snap.decodeMs).toBe(500);
    expect(snap.turnAvgTokPerSec).toBeCloseTo(200, 1);
  });
});

describe("InferenceTelemetryStore buffered burst settlement guard", () => {
  it("skips distorted decode and prefill rates when a buffered burst call collapses decodeMs", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    // First call: normal streaming at 200 tok/s decode, 2000 tok/s prefill.
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x" });
    clock.now = 500;
    // "normal chunk" + 360 ASCII chars = ~90.75 est tokens, so the 200 reported
    // outputTokens stays within 2.5x of what was actually streamed (2.20x).
    store.onDelta("t1", "text", `normal chunk${"a".repeat(360)}`);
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

  it("skips sub-50ms decodeMs settlements regardless of token count", () => {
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

  it("skips distorted short tool-call settlements when reported outputTokens far exceeds streamed tokens (HORIZON-DeepSeek shape)", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    // Baseline normal streaming call: ~300 tok/s (156 tokens in 520ms).
    // Streamed as 4 frames of 150 ASCII chars (37.5 est tokens each = 150 est
    // tokens total), so no frame trips the single-frame burst rule (>128 tokens).
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "HORIZON-DeepSeek" });
    for (const ts of [500, 673, 846, 1020]) {
      clock.now = ts;
      store.onDelta("t1", "text", "a".repeat(150)); // 37.5 est tokens
    }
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

    // Short bash tool call: 6.75 est streamed tokens, 40 outputTokens, 65ms decodeMs (5.93x mismatch).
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
});

describe("InferenceTelemetryStore turn boundary and callSeq scoping", () => {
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
});

describe("inference telemetry preference helpers", () => {
  it("parses only strict boolean true as enabled (parseInferenceTelemetry and inferenceTelemetryFromSettings)", () => {
    const rows: Array<[string, unknown, boolean]> = [
      ["boolean true", true, true],
      ["boolean false", false, false],
      ["string 'true'", "true", false],
      ["number 1", 1, false],
      ["null", null, false],
      ["undefined", undefined, false],
    ];
    for (const [label, input, expected] of rows) {
      expect(parseInferenceTelemetry(input), `parse: ${label}`).toBe(expected);
      expect(
        inferenceTelemetryFromSettings({ [INFERENCE_TELEMETRY_KEY]: input }),
        `from settings: ${label}`,
      ).toBe(expected);
    }
    expect(inferenceTelemetryFromSettings({}), "missing key").toBe(false);
    expect(inferenceTelemetryFromSettings(null), "null settings").toBe(false);
    expect(inferenceTelemetryFromSettings(undefined), "undefined settings").toBe(false);
  });

  it("writes inference_telemetry_enabled via ui/settings/write", async () => {
    const call = vi.fn().mockResolvedValue({ ok: true });
    await writeInferenceTelemetry(call, true);
    expect(call).toHaveBeenCalledWith("ui/settings/write", {
      inference_telemetry_enabled: true,
    });
  });
});
