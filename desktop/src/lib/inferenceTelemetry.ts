import { createDecodeStreamFormatter, type DecodeStreamFormatter } from "./decodeStreamFormatter";

/**
 * 实验开关名（`yi-agent-flags` 注册表里的同名字面量）。
 *
 * 前端只认这一个拼写：握手读 `flags/list`、设置页写 `flags/set`、App 回灌
 * 权威值全都引用它，避免同一串常量在三处各写一遍漂移。
 */
export const INFERENCE_TELEMETRY_FLAG = "inference_telemetry";

export type InferencePhase = "idle" | "prefill" | "decode" | "tool";

export type WaterfallChannel = "decode" | "reasoning" | "text";

export interface InferenceCallRecord {
  callSeq: number;
  model: string;
  inputTokens: number | null;
  outputTokens: number | null;
  ttftMs: number | null;
  decodeMs: number;
  totalMs: number;
  tokPerSec: number | null;
  estimated: boolean;
  aborted: boolean;
}

export interface ThroughputSample {
  ts: number;
  tokPerSec: number;
  settled?: boolean;
}

export interface WaterfallLine {
  id: number;
  channel: WaterfallChannel;
  text: string;
}

export interface ThreadTelemetrySnapshot {
  phase: InferencePhase;
  model: string | null;
  liveTokPerSec: number | null;
  turnAvgTokPerSec: number | null;
  peakTokPerSec: number | null;
  lastTtftMs: number | null;
  lastOutputTokens: number | null;
  lastEstimated: boolean;
  prefillMs: number;
  decodeMs: number;
  toolMs: number;
  samples: readonly ThroughputSample[];
  calls: readonly InferenceCallRecord[];
  waterfall: readonly WaterfallLine[];
}

/**
 * 空快照：`snapshot()` 对一条从没收到过遥测的会话返回的就是这一份。
 *
 * 导出成常量而非在每个调用点各写一份字面量：调用方（面板、App）需要它做
 * 「开关开着但还没有数据」的占位，两处各写一份必然有一天漂移。
 */
export const EMPTY_INFERENCE_SNAPSHOT: ThreadTelemetrySnapshot = Object.freeze({
  phase: "idle",
  model: null,
  liveTokPerSec: null,
  turnAvgTokPerSec: null,
  peakTokPerSec: null,
  lastTtftMs: null,
  lastOutputTokens: null,
  lastEstimated: false,
  prefillMs: 0,
  decodeMs: 0,
  toolMs: 0,
  // 三个数组也要各自冻结：`Object.freeze` 只冻结自身属性，浅冻结下调用方
  // 仍能 `snapshot.samples.push(...)` 把共享常量改脏，之后所有「空」快照都变。
  samples: Object.freeze([] as ThroughputSample[]),
  calls: Object.freeze([] as InferenceCallRecord[]),
  waterfall: Object.freeze([] as WaterfallLine[]),
});

export interface CallStartedPayload {
  model: string;
}

export interface CallCompletedPayload {
  outputTokens: number | null;
  decodeMs: number;
  ttftMs: number | null;
  totalMs: number;
  aborted: boolean;
  inputTokens?: number | null;
}

export interface ToolTimingPayload {
  durationMs: number;
}

export interface InferenceTelemetryStoreOptions {
  now?: () => number;
  scheduleFrame?: (cb: () => void) => void;
}

export const MAX_WATERFALL_LINES = 120;
export const MAX_WATERFALL_BYTES = 16 * 1024;
export const MAX_SAMPLES = 60;
export const MAX_CALLS = 50;
export const LIVE_WINDOW_MS = 500;
export const LIVE_RATE_REFRESH_INTERVAL_MS = 1000;
export const SAMPLE_INTERVAL_MS = 500;

const encoder = new TextEncoder();

function byteLength(text: string): number {
  return encoder.encode(text).length;
}

function estimateTokens(text: string): number {
  let tokens = 0;
  for (let i = 0; i < text.length; i += 1) {
    tokens += text.charCodeAt(i) < 128 ? 0.25 : 0.67;
  }
  return tokens;
}

interface Arrival {
  ts: number;
  tokens: number;
}

interface ThreadState {
  phase: InferencePhase;
  model: string | null;
  calls: InferenceCallRecord[];
  samples: ThroughputSample[];
  waterfall: WaterfallLine[];
  waterfallBytes: number;
  openLines: Partial<Record<WaterfallChannel, number>>;
  formatter: DecodeStreamFormatter;
  arrivals: Arrival[];
  /**
   * 展示用的实时速率与上次刷新时刻。
   *
   * `liveTokPerSec` 是界面上唯一的速度读数（侧边栏与状态栏同源），但它是
   * 500ms 滑动窗口的瞬时值，每个 delta 都会变——每秒跳动几十次根本读不清。
   * 这里只在 `LIVE_RATE_REFRESH_INTERVAL_MS` 到期（或首个有效值）时才刷新它，
   * 之后的 `snapshot()` 一直返回同一个数字。
   */
  displayedLiveTokPerSec: number | null;
  lastLiveRateUpdateTs: number | null;
  lastSampleTs: number;
  prefillMs: number;
  decodeMs: number;
  toolMs: number;
  turnSumOutputTokens: number;
  turnSumDecodeMs: number;
  peakTokPerSec: number | null;
  lastTtftMs: number | null;
  lastOutputTokens: number | null;
  lastEstimated: boolean;
  callSeq: number;
}

function createThreadState(now: number): ThreadState {
  return {
    phase: "idle",
    model: null,
    calls: [],
    samples: [],
    waterfall: [],
    waterfallBytes: 0,
    openLines: {},
    formatter: createDecodeStreamFormatter(),
    arrivals: [],
    displayedLiveTokPerSec: null,
    lastLiveRateUpdateTs: null,
    lastSampleTs: now,
    prefillMs: 0,
    decodeMs: 0,
    toolMs: 0,
    turnSumOutputTokens: 0,
    turnSumDecodeMs: 0,
    peakTokPerSec: null,
    lastTtftMs: null,
    lastOutputTokens: null,
    lastEstimated: false,
    callSeq: 0,
  };
}

let nextLineId = 1;

export class InferenceTelemetryStore {
  private readonly threads = new Map<string, ThreadState>();
  private readonly listeners = new Set<() => void>();
  private readonly now: () => number;
  private readonly scheduleFrame: (cb: () => void) => void;
  private frameScheduled = false;

  constructor(options: InferenceTelemetryStoreOptions = {}) {
    this.now =
      options.now ??
      (() => {
        // 滑动窗口的差值必须是单调的：`Date.now()` 会被 NTP 回拨拉成负数。
        // `performance.now()` 单调且精度更高，缺失时（老运行时/测试）再退回。
        if (typeof performance !== "undefined" && typeof performance.now === "function") {
          return performance.now();
        }
        return typeof Date !== "undefined" ? Date.now() : 0;
      });
    this.scheduleFrame =
      options.scheduleFrame ??
      ((cb) => {
        if (typeof requestAnimationFrame === "function") {
          requestAnimationFrame(() => cb());
        } else {
          setTimeout(cb, 16);
        }
      });
  }

  onTurnStarted(threadId: string): void {
    const existing = this.threads.get(threadId);
    const samples = existing ? existing.samples : []; // keep the wave tail across turns
    const fresh = createThreadState(this.now());
    fresh.samples = samples;
    this.threads.set(threadId, fresh);
    this.notify();
  }

  onTurnCompleted(threadId: string): void {
    const state = this.threads.get(threadId);
    if (!state) return;
    state.phase = "idle";
    state.arrivals = [];
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    this.notify();
  }

  onCallStarted(threadId: string, payload: CallStartedPayload): void {
    const state = this.ensure(threadId);
    state.phase = "prefill";
    state.model = payload.model;
    state.callSeq += 1;
    state.formatter.reset();
    state.openLines = {};
    state.arrivals = [];
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    state.lastSampleTs = this.now();
    this.notify();
  }

  onDelta(threadId: string, channel: WaterfallChannel, text: string): void {
    if (!text) return;
    const state = this.ensure(threadId);
    const now = this.now();

    if (state.phase !== "tool") {
      state.phase = "decode";
    }

    state.arrivals.push({ ts: now, tokens: estimateTokens(text) });
    this.pruneArrivals(state, now);

    const readable = channel === "decode" ? state.formatter.push(text) : text;
    if (readable) {
      this.pushWaterfall(state, channel, readable);
    }

    this.pushSampleIfDue(state, now, false);
    this.notify();
  }

  onCallCompleted(threadId: string, payload: CallCompletedPayload): void {
    const state = this.ensure(threadId);
    const now = this.now();
    const { outputTokens, decodeMs, ttftMs, totalMs, aborted } = payload;

    const estimated = outputTokens == null;
    let tokPerSec: number | null = null;
    if (!aborted && !estimated && decodeMs > 0 && outputTokens !== 0) {
      const rate = outputTokens / (decodeMs / 1000);
      tokPerSec = Number.isFinite(rate) ? rate : null;
    }

    const record: InferenceCallRecord = {
      callSeq: state.callSeq,
      model: state.model ?? "",
      inputTokens: payload.inputTokens ?? null,
      outputTokens,
      ttftMs,
      decodeMs,
      totalMs,
      tokPerSec,
      estimated,
      aborted,
    };
    state.calls.push(record);
    if (state.calls.length > MAX_CALLS) {
      state.calls.splice(0, state.calls.length - MAX_CALLS);
    }

    state.lastTtftMs = ttftMs;
    state.lastOutputTokens = outputTokens;
    state.lastEstimated = estimated;

    if (!aborted) {
      state.prefillMs += Number.isFinite(ttftMs) ? (ttftMs as number) : 0;
      state.decodeMs += Number.isFinite(decodeMs) ? decodeMs : 0;
      if (tokPerSec != null && outputTokens != null) {
        state.turnSumOutputTokens += outputTokens;
        state.turnSumDecodeMs += decodeMs;
        if (state.peakTokPerSec == null || tokPerSec > state.peakTokPerSec) {
          state.peakTokPerSec = tokPerSec;
        }
      }
    }

    // Prune before reading the window: stale arrivals must not inflate the live
    // rate that backs the settlement sample.
    this.pruneArrivals(state, now);
    const live = this.computeLiveRate(state, now);
    // Aborted calls never push a settled sample: their rate is unknown, and a
    // zero would draw a misleading dip at the end of the waveform.
    // 只有真拿到速率才落结算点：`tokPerSec` 与窗口内实测都为 null（解码时长为 0
    // 或输出 token 未知）时补 0 会在波形末端画一个没有依据的深谷。
    const settled = tokPerSec ?? live;
    if (!aborted && settled != null) {
      this.pushSample(state, now, settled, true);
    }

    // Clear live window and throttled display rate so the UI switches immediately
    // to the settled turnAvg/peak rate without waiting out the 1s display cadence.
    state.arrivals = [];
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;

    // Phase is owned by call lifecycle: the next onCallStarted resets it to
    // "prefill", onToolTiming flips it to "tool", onTurnCompleted to "idle".
    this.notify();
  }

  onToolTiming(threadId: string, payload: ToolTimingPayload): void {
    const state = this.ensure(threadId);
    const duration = Number.isFinite(payload.durationMs) ? payload.durationMs : 0;
    state.toolMs += duration;
    state.phase = "tool";
    this.notify();
  }

  snapshot(threadId: string): ThreadTelemetrySnapshot {
    const state = this.threads.get(threadId);
    if (!state) return EMPTY_INFERENCE_SNAPSHOT;

    const now = this.now();
    this.pruneArrivals(state, now);
    const liveTokPerSec = this.resolveDisplayedLiveRate(state, now);

    let turnAvgTokPerSec: number | null = null;
    if (state.turnSumDecodeMs > 0) {
      const avg = state.turnSumOutputTokens / (state.turnSumDecodeMs / 1000);
      turnAvgTokPerSec = Number.isFinite(avg) ? avg : null;
    }

    return {
      phase: state.phase,
      model: state.model,
      liveTokPerSec,
      turnAvgTokPerSec,
      peakTokPerSec: state.peakTokPerSec,
      lastTtftMs: state.lastTtftMs,
      lastOutputTokens: state.lastOutputTokens,
      lastEstimated: state.lastEstimated,
      prefillMs: state.prefillMs,
      decodeMs: state.decodeMs,
      toolMs: state.toolMs,
      samples: state.samples.slice(),
      calls: state.calls.slice(),
      waterfall: state.waterfall.slice(),
    };
  }

  clearAll(): void {
    this.threads.clear();
    this.notify();
  }

  subscribe(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => {
      this.listeners.delete(fn);
    };
  }

  private ensure(threadId: string): ThreadState {
    let state = this.threads.get(threadId);
    if (!state) {
      state = createThreadState(this.now());
      this.threads.set(threadId, state);
    }
    return state;
  }

  private pruneArrivals(state: ThreadState, now: number): void {
    const cutoff = now - LIVE_WINDOW_MS;
    let drop = 0;
    while (drop < state.arrivals.length && state.arrivals[drop].ts <= cutoff) {
      drop += 1;
    }
    if (drop > 0) state.arrivals.splice(0, drop);
  }

  /**
   * 即时速率 → 展示速率。首次拿到有效值立即显示（避免第 1 秒干等 `--`），
   * 之后每 `LIVE_RATE_REFRESH_INTERVAL_MS` 才换一次数字；
   * 窗口过期（`raw === null`）则立刻清零，不残留过期的实时读数。
   */
  private resolveDisplayedLiveRate(state: ThreadState, now: number): number | null {
    const raw = this.computeLiveRate(state, now);
    if (raw == null) {
      state.displayedLiveTokPerSec = null;
      state.lastLiveRateUpdateTs = null;
      return null;
    }
    if (
      state.displayedLiveTokPerSec == null ||
      state.lastLiveRateUpdateTs == null ||
      now - state.lastLiveRateUpdateTs >= LIVE_RATE_REFRESH_INTERVAL_MS
    ) {
      state.displayedLiveTokPerSec = raw;
      state.lastLiveRateUpdateTs = now;
    }
    return state.displayedLiveTokPerSec;
  }

  private computeLiveRate(state: ThreadState, now: number): number | null {
    if (state.arrivals.length === 0) return null;
    const last = state.arrivals[state.arrivals.length - 1];
    if (now - last.ts > LIVE_WINDOW_MS) return null;
    let tokens = 0;
    for (const arrival of state.arrivals) tokens += arrival.tokens;
    const rate = tokens / (LIVE_WINDOW_MS / 1000);
    return Number.isFinite(rate) ? rate : null;
  }

  private pushWaterfall(state: ThreadState, channel: WaterfallChannel, text: string): void {
    const parts = text.split("\n");
    let startIndex = 0;

    // Token-by-token streaming arrives mid-line: when this channel's trailing
    // line is still open, extend it instead of starting a new one.
    const open = this.openLineFor(state, channel);
    if (open) {
      const head = parts[0];
      if (head) {
        // 替换元素而不是原地追加：`snapshot()` 只 `slice()` 浅拷贝数组，
        // 原地改 `open.text` 会同时改掉**已经发出去**的快照——React 侧读到
        // 上一帧的旧快照会跟着变，内存里的历史也随之被篡改。
        const idx = state.waterfall.indexOf(open);
        if (idx >= 0) {
          state.waterfall[idx] = { ...open, text: open.text + head };
          state.openLines[channel] = open.id;
        }
        state.waterfallBytes += byteLength(head);
      }
      if (parts.length === 1) {
        this.trimWaterfall(state);
        return;
      }
      delete state.openLines[channel];
      startIndex = 1;
    }

    for (let i = startIndex; i < parts.length; i += 1) {
      const part = parts[i];
      if (part) {
        const id = nextLineId;
        nextLineId += 1;
        state.waterfall.push({ id, channel, text: part });
        state.waterfallBytes += byteLength(part);
        // The final non-empty part is open; anything before a "\n" is closed.
        if (i === parts.length - 1) state.openLines[channel] = id;
        else delete state.openLines[channel];
      } else if (i === parts.length - 1) {
        // Chunk ended with "\n": nothing on this channel is open anymore.
        delete state.openLines[channel];
      }
    }

    this.trimWaterfall(state);
  }

  private openLineFor(state: ThreadState, channel: WaterfallChannel): WaterfallLine | null {
    const id = state.openLines[channel];
    if (id == null) return null;
    for (let i = state.waterfall.length - 1; i >= 0; i -= 1) {
      if (state.waterfall[i].id === id) return state.waterfall[i];
    }
    delete state.openLines[channel];
    return null;
  }

  private trimWaterfall(state: ThreadState): void {
    while (state.waterfall.length > MAX_WATERFALL_LINES) {
      const removed = state.waterfall.shift();
      if (removed) state.waterfallBytes -= byteLength(removed.text);
    }
    while (state.waterfallBytes > MAX_WATERFALL_BYTES && state.waterfall.length > 0) {
      const removed = state.waterfall.shift();
      if (!removed) break;
      state.waterfallBytes -= byteLength(removed.text);
    }
    if (state.waterfall.length === 0) {
      state.waterfallBytes = 0;
      return;
    }
    for (const openChannel of Object.keys(state.openLines) as WaterfallChannel[]) {
      const id = state.openLines[openChannel];
      if (id == null) continue;
      if (!state.waterfall.some((line) => line.id === id)) {
        delete state.openLines[openChannel];
      }
    }
  }

  private pushSampleIfDue(state: ThreadState, now: number, settled: boolean): void {
    if (now - state.lastSampleTs < SAMPLE_INTERVAL_MS) return;
    const live = this.computeLiveRate(state, now) ?? 0;
    this.pushSample(state, now, live, settled);
  }

  private pushSample(
    state: ThreadState,
    now: number,
    tokPerSec: number,
    settled: boolean,
  ): void {
    const safe = Number.isFinite(tokPerSec) ? tokPerSec : 0;
    state.samples.push({ ts: now, tokPerSec: safe, ...(settled ? { settled: true } : {}) });
    if (state.samples.length > MAX_SAMPLES) {
      state.samples.splice(0, state.samples.length - MAX_SAMPLES);
    }
    state.lastSampleTs = now;
  }

  private notify(): void {
    if (this.frameScheduled) return;
    this.frameScheduled = true;
    this.scheduleFrame(() => {
      this.frameScheduled = false;
      for (const listener of this.listeners) listener();
    });
  }
}
