import { RPC } from "./routes";
import type { HostSettingsCall } from "./dynamicIsland";
import { createDecodeStreamFormatter, type DecodeStreamFormatter } from "./decodeStreamFormatter";

/**
 * 「推理速度可视化」开关——宿主级偏好，落在 `<workdir>/.yi-agent/preferences.json`。
 *
 * 已从 `yi-agent-flags` 毕业进入「特色功能」页，键名与 Rust 侧
 * `settings_store::INFERENCE_TELEMETRY_KEY` 逐字一致。
 */
export const INFERENCE_TELEMETRY_KEY = "inference_telemetry_enabled";

/** 只有严格布尔 `true` 才算开，其余一律按关处理（fail-closed）。 */
export function parseInferenceTelemetry(raw: unknown): boolean {
  return raw === true;
}

/** 从 `ui/settings/read` 应答中读取推理速度可视化开关。 */
export function inferenceTelemetryFromSettings(
  settings: Record<string, unknown> | null | undefined,
): boolean {
  if (!settings) return false;
  return parseInferenceTelemetry(settings[INFERENCE_TELEMETRY_KEY]);
}

/** 通过 `ui/settings/write` 持久化推理速度可视化开关。 */
export async function writeInferenceTelemetry(
  call: HostSettingsCall,
  enabled: boolean,
): Promise<void> {
  await call(RPC.uiSettingsWrite, { [INFERENCE_TELEMETRY_KEY]: enabled });
}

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
  /**
   * 本会话最近一次测出的 Prefill 速度（`tokens / (ttft_ms / 1000)`）。
   *
   * 首字到达时先用 `prefill_est / 已等待时长` 估一个值让读数立刻有内容，
   * 调用结算时再用权威的 `input_tokens / ttft_ms` 覆盖。
   */
  prefillTokPerSec: number | null;
  /**
   * 界面展示用的 Decode 速度，解析优先级
   * `liveTokPerSec ?? callLastLiveTokPerSec ?? turnAvgTokPerSec ?? lastDecodeTokPerSec`。
   *
   * 新回合刚开、本轮还没有任何新速率时回退到同会话上一次**已结算**的值，
   * 这样侧栏与状态栏都不会回退成空；被中断调用的瞬时速率不会写进该兜底。
   */
  decodeTokPerSec: number | null;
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
  prefillTokPerSec: null,
  decodeTokPerSec: null,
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
  /** 后端对本次 prompt 的 token 数估算（`prefill_est`）。 */
  prefillEst?: number | null;
  /**
   * 本次调用的序号（宿主自增）。用于丢弃上一调用迟到的帧；
   * 老调用方/老宿主不传时不做任何 `callSeq` 匹配限制。
   */
  callSeq?: number;
}

export interface CallCompletedPayload {
  outputTokens: number | null;
  decodeMs: number;
  ttftMs: number | null;
  totalMs: number;
  aborted: boolean;
  inputTokens?: number | null;
  /**
   * 服务端扣减缓存命中后的未命中 prefill token 数；`0` 表示 100% 命中缓存。
   * 旧版后端不下发该字段（`undefined`）时回退到 `inputTokens`。
   */
  prefillTokens?: number | null;
  /** 本次调用的序号；与当前活跃调用不符的迟到结算帧直接丢弃。 */
  callSeq?: number;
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
export const LIVE_WINDOW_MS = 5000;
export const MIN_LIVE_WINDOW_MS = 500;
export const LIVE_RATE_REFRESH_INTERVAL_MS = 1000;
export const SAMPLE_INTERVAL_MS = 500;
export const MAX_LIVE_DELTA_TOKENS = 128;
export const LIVE_BURST_WINDOW_MS = 100;
export const MAX_LIVE_BURST_WINDOW_TOKENS = 256;
export const BURST_MIN_DECODE_MS = 50;
export const BURST_LARGE_DELTA_MIN_TOKENS = 64;
export const BURST_LARGE_DELTA_MAX_DECODE_MS = 1000;
export const BURST_MISMATCH_MIN_OUTPUT_TOKENS = 24;
export const BURST_MISMATCH_MAX_RATIO = 2.5;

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

/**
 * 严格正有限值，否则 `null`。
 *
 * 速率换算的分母来自毫秒时长，分子来自后端字段——两者都可能是 `0`、`null`
 * 或 `NaN`（老宿主缺字段）。这里一次性收敛：非正数直接当没有，避免下游到处
 * 写 `> 0 && Number.isFinite` 的重复守卫，也避免 `Infinity` 进到 SVG 属性里。
 */
function positiveFinite(v: number | null | undefined): number | null {
  if (v == null || !Number.isFinite(v) || v <= 0) return null;
  return v;
}

/**
 * 识别「上游缓冲整包突发」导致的失真结算调用。
 *
 * 上游把整段输出攒成一帧下发时，`decodeMs` 会塌缩成几十毫秒（甚至 0），
 * 用它做分母会把 3500 token 算成 7000+ tok/s；这样的 rate 只能污染展示。
 * 三种典型形态：
 * 1. 极小分母：`decodeMs < 50ms`（无论多少 token，分母本身不可信）；
 * 2. 单帧超大 delta（> 128 token）且后端没能用 ToolUseStart 修正 decodeMs
 *    （仍 < 1000ms）；
 * 3. 结算 `outputTokens` 远超本次真正流下来的估算 token（> 2.5 倍且
 *    `outputTokens >= 24`）——隐藏推理或整包补发让上报 token 与解码时长
 *    对不上。
 * 返回 false 表示正常结算，绝不做任何 tok/s 上限裁剪——真快的流式模型不受影响。
 */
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
  /** 本次调用首个正常（非突包）delta 的时刻；`< MIN_LIVE_WINDOW_MS` 的预热期内不出实时速率。 */
  decodeStartedAt: number | null;
  /**
   * 展示用的实时速率与上次刷新时刻。
   *
   * `liveTokPerSec` 是界面上唯一的速度读数（侧边栏与状态栏同源），但它是
   * 滑动窗口的瞬时值，每个 delta 都会变——每秒跳动几十次根本读不清。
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
  /**
   * 当前活跃调用的序号（来自宿主下发的 `call_seq`），`null` 表示「未声明」。
   *
   * 与上面那个本地自增计数器 `callSeq` 是两件事：那个只用于给
   * `InferenceCallRecord.callSeq` 编号，这个用来识别「上一调用迟到的帧」。
   */
  activeCallSeq: number | null;
  /** 本次调用开始的时刻，用于首字时估算 Prefill 耗时。 */
  callStartedAt: number | null;
  /** `thread/inference/started` 带来的 prompt token 估算。 */
  currentPrefillEst: number | null;
  /** 本次调用的首字是否已到——Prefill 速率只在该调用的第一个 delta 上估算一次。 */
  prefillMeasuredThisCall: boolean;
  /** 本会话最近一次有效的 Prefill 速度；跨回合保留。 */
  prefillTokPerSec: number | null;
  /** 本会话最近一次测出的 Decode 速度；跨回合保留，供 `decodeTokPerSec` 兜底。 */
  lastDecodeTokPerSec: number | null;
  /**
   * 本次调用流式过程中**未经结算确认**的最近展示速率。
   *
   * 与 `lastDecodeTokPerSec`（会话级、只由权威结算写入）分开存：调用被中断或
   * 中途失败时，这份瞬时值不能污染「最近一次有效 Decode 速度」的兜底。
   * 每次回合/调用边界都清零，只在当前调用内有效。
   */
  callLastLiveTokPerSec: number | null;
  /**
   * `onTurnStarted` 只打标记，不立刻清零本轮累计。
   *
   * 新回合刚开时面板要继续展示上一回合的读数（时长、占比、均速），所以清零必须
   * 推迟到新回合**第一次真的产生指标**时（首次非 aborted 结算，或首次工具耗时），
   * 否则等待首字期间会整屏回退成 `--`。
   */
  pendingTurnReset: boolean;
  /** 本次 LLM 调用是否已结算；为 true 时丢弃后续游离/工具期 delta，直到下一次 `onCallStarted` 或新回合。 */
  callCompleted: boolean;
  /** 本次 LLM 调用收到的非空 delta 帧数。 */
  callDeltaCount: number;
  /** 本次 LLM 调用单帧最大估算 token 数，用于识别上游缓冲突发整包。 */
  callMaxDeltaTokens: number;
  /** 本次 LLM 调用所有 delta 累计的估算 token 数，用于识别上报 token 与实流严重不符的失真结算。 */
  callStreamedTokens: number;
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
    decodeStartedAt: null,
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
    activeCallSeq: null,
    callStartedAt: null,
    currentPrefillEst: null,
    prefillMeasuredThisCall: false,
    prefillTokPerSec: null,
    lastDecodeTokPerSec: null,
    callLastLiveTokPerSec: null,
    pendingTurnReset: false,
    callCompleted: false,
    callDeltaCount: 0,
    callMaxDeltaTokens: 0,
    callStreamedTokens: 0,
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

  /**
   * 新回合开始：**保留**本会话已测出的所有读数，只标记「本轮累计待清零」。
   *
   * 旧实现直接换一份全新状态（只带过 `samples`），于是每次新回合侧栏与状态栏
   * 都退回 `--`。现在改为原地保留 `model` / `prefillTokPerSec` /
   * `lastDecodeTokPerSec` / `lastTtftMs` / `lastOutputTokens` /
   * `prefillMs` / `decodeMs` / `toolMs` / `peakTokPerSec` / 波形 / 瀑布，
   * 只清空与「当前正在流式」相关的瞬态字段，等新回合真的产出指标再由
   * `applyPendingTurnReset` 干净切换。
   */
  onTurnStarted(threadId: string): void {
    const state = this.ensure(threadId);
    state.pendingTurnReset = true;
    state.callCompleted = false;
    state.activeCallSeq = null;
    state.callDeltaCount = 0;
    state.callMaxDeltaTokens = 0;
    state.callStreamedTokens = 0;
    state.callLastLiveTokPerSec = null;
    // 回合边界没有正在进行的调用：phase 回到 idle（旧实现靠整份新状态达到同一
    // 效果）。这只影响阶段字段，不动任何已保留的读数。
    state.phase = "idle";
    state.arrivals = [];
    state.decodeStartedAt = null;
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    state.openLines = {};
    state.formatter.reset();
    this.notify();
  }

  onTurnCompleted(threadId: string): void {
    const state = this.threads.get(threadId);
    if (!state) return;
    // 回合已结束：置 true 才能挡住迟到/游离的 decodeDelta——否则它会把
    // phase 从 idle 拉回 "decode" 并重新点亮实时窗口（spec §2.4）。
    state.callCompleted = true;
    state.activeCallSeq = null;
    state.callDeltaCount = 0;
    state.callMaxDeltaTokens = 0;
    state.callStreamedTokens = 0;
    state.callLastLiveTokPerSec = null;
    state.phase = "idle";
    state.arrivals = [];
    state.decodeStartedAt = null;
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    this.notify();
  }

  onCallStarted(threadId: string, payload: CallStartedPayload): void {
    const state = this.ensure(threadId);
    const now = this.now();
    state.callCompleted = false;
    state.phase = "prefill";
    state.model = payload.model;
    state.callSeq += 1;
    state.callDeltaCount = 0;
    state.callMaxDeltaTokens = 0;
    state.callStreamedTokens = 0;
    state.callLastLiveTokPerSec = null;
    state.formatter.reset();
    state.openLines = {};
    state.arrivals = [];
    state.decodeStartedAt = null;
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    state.lastSampleTs = now;
    // 新调用的 prefill 计时起点。上一次测出的 prefill/decode 速度一律保留。
    state.callStartedAt = now;
    state.activeCallSeq = payload.callSeq ?? null;
    state.currentPrefillEst = positiveFinite(payload.prefillEst);
    state.prefillMeasuredThisCall = false;
    this.notify();
  }

  onDelta(threadId: string, channel: WaterfallChannel, text: string, callSeq?: number): void {
    if (!text) return;
    const state = this.ensure(threadId);
    if (state.callCompleted) return;
    // 错配的迟到帧（上一调用的残余）：当前调用已声明序号时只认自己那一号。
    // 任一侧未声明（老宿主不传 `call_seq`）时不设限，保持向后兼容。
    if (callSeq != null && state.activeCallSeq != null && callSeq !== state.activeCallSeq) {
      return;
    }
    const now = this.now();

    if (state.phase !== "tool") {
      state.phase = "decode";
    }

    const tokens = estimateTokens(text);
    state.callDeltaCount += 1;
    state.callStreamedTokens += tokens;
    if (tokens > state.callMaxDeltaTokens) {
      state.callMaxDeltaTokens = tokens;
    }

    // 单帧超限只挡住「整包一帧」；上游还会把整段输出切碎成若干 <=128 token 的帧
    // 连发（实测 10 帧 125 token 在 90ms 内到齐），逐帧看都「正常」，合计仍能在
    // 一个 100ms 窗口里灌进 1250 token 造出 2500 tok/s 的假峰值。这里按窗口累计
    // 判定：窗口内已入账 token + 本帧超过上限就整帧丢弃，不切割。
    const burstCutoff = now - LIVE_BURST_WINDOW_MS;
    let recentBurstTokens = 0;
    for (let i = state.arrivals.length - 1; i >= 0; i -= 1) {
      if (state.arrivals[i].ts < burstCutoff) break;
      recentBurstTokens += state.arrivals[i].tokens;
    }
    const isBurstDelta =
      tokens > MAX_LIVE_DELTA_TOKENS ||
      recentBurstTokens + tokens > MAX_LIVE_BURST_WINDOW_TOKENS;
    if (!isBurstDelta) {
      if (state.decodeStartedAt === null) {
        state.decodeStartedAt = now;
      }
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

  onCallCompleted(threadId: string, payload: CallCompletedPayload): void {
    const state = this.ensure(threadId);
    // 上一调用迟到的结算帧绝不能关掉当前这次调用（spec §2.4）。
    if (
      payload.callSeq != null &&
      state.activeCallSeq != null &&
      payload.callSeq !== state.activeCallSeq
    ) {
      return;
    }
    const now = this.now();
    const { outputTokens, decodeMs, ttftMs, totalMs, aborted } = payload;

    const estimated = outputTokens == null;
    const bufferedBurst =
      !aborted &&
      isBufferedBurstCall(
        outputTokens,
        decodeMs,
        state.callDeltaCount,
        state.callMaxDeltaTokens,
        state.callStreamedTokens,
      );
    let tokPerSec: number | null = null;
    if (!aborted && !bufferedBurst && !estimated && decodeMs > 0 && outputTokens !== 0) {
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

    // 只有真拿到值才覆盖：一次 aborted 或缺字段的调用不该把已有数字刷成空。
    // TTFT 同理：被中断的调用即便回报了局部等待时间，也不是这次 Prefill 的
    // 完整首字耗时，不能拿它盖掉上一次有效结算的值。
    if (!aborted && ttftMs != null && Number.isFinite(ttftMs)) {
      state.lastTtftMs = ttftMs;
    }
    if (!aborted && (outputTokens != null || state.lastOutputTokens == null)) {
      state.lastOutputTokens = outputTokens;
      state.lastEstimated = estimated;
    }

    if (!aborted) {
      // 新回合的第一次有效结算：先清掉上一回合的累计，再写入本回合数据。
      this.applyPendingTurnReset(state);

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
        !bufferedBurst &&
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
    const settled = bufferedBurst ? null : (tokPerSec ?? live);
    if (!aborted && settled != null) {
      this.pushSample(state, now, settled, true);
      // 结算速率是本会话最近一次有效 Decode 速度，新回合/等待首字时用它兜底。
      state.lastDecodeTokPerSec = settled;
    }

    // Clear live window and throttled display rate so the UI switches immediately
    // to the settled turnAvg/peak rate without waiting out the 1s display cadence.
    state.arrivals = [];
    state.decodeStartedAt = null;
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;

    // Phase is owned by call lifecycle: the next onCallStarted resets it to
    // "prefill", onToolTiming flips it to "tool", onTurnCompleted to "idle".
    state.callCompleted = true;
    state.activeCallSeq = null;
    state.callDeltaCount = 0;
    state.callMaxDeltaTokens = 0;
    state.callStreamedTokens = 0;
    state.callLastLiveTokPerSec = null;
    this.notify();
  }

  onToolTiming(threadId: string, payload: ToolTimingPayload): void {
    const state = this.ensure(threadId);
    const duration = Number.isFinite(payload.durationMs) ? payload.durationMs : 0;
    // 新回合的工具耗时也必须只算本回合：旧回合的 prefill/decode 累计若还挂着，
    // 直接累加会把两轮混在一起。
    if (duration > 0) {
      this.applyPendingTurnReset(state);
    }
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
      prefillTokPerSec: state.prefillTokPerSec,
      // 四级兜底：活跃解码显示节流后的实时速率 → 本调用最近一次实时读数
      // （刷新的 1s 节流间隙里保持不闪空）→ 本轮已结算的均速 → 本会话上一次
      // 测出的值（新回合等待期间也不闪成空）。
      decodeTokPerSec:
        liveTokPerSec ??
        state.callLastLiveTokPerSec ??
        turnAvgTokPerSec ??
        state.lastDecodeTokPerSec,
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

  /**
   * 把「本轮累计」干净切换到新回合。
   *
   * 只在本轮第一次写入有效指标前调用（`pendingTurnReset` 为真时），清的是
   * `prefillMs` / `decodeMs` / `toolMs` / 均速分子分母 / 峰值这些**按回合**
   * 统计的量；`prefillTokPerSec` 与 `lastDecodeTokPerSec` 是**按会话**保留的
   * 最近读数，绝不在这里清。
   */
  private applyPendingTurnReset(state: ThreadState): void {
    if (!state.pendingTurnReset) return;
    state.prefillMs = 0;
    state.decodeMs = 0;
    state.toolMs = 0;
    state.turnSumOutputTokens = 0;
    state.turnSumDecodeMs = 0;
    state.peakTokPerSec = null;
    state.pendingTurnReset = false;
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
   * 即时速率 → 展示速率。首次拿到有效值立即显示（500ms 预热后立刻有读数，
   * 不用再等一拍节流），之后每 `LIVE_RATE_REFRESH_INTERVAL_MS` 才换一次数字；
   * 窗口过期（`raw === null`）则立刻清零，不残留过期的实时读数。
   *
   * 每次展示值真的刷新时同步记进 `callLastLiveTokPerSec`：解码中短暂停顿超过
   * `LIVE_WINDOW_MS` 会让实时窗口先归空，靠这份「本次调用最近测出的解码速率」继续展示，
   * 而不是闪一下空态。它**不**写 `lastDecodeTokPerSec`——那是会话级、只由权威结算
   * 写入的兜底，被中断的调用不该把自己的瞬时值留在那里。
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
      state.callLastLiveTokPerSec = raw;
    }
    return state.displayedLiveTokPerSec;
  }

  /**
   * 5 秒自适应滑动窗口的即时速率。
   *
   * 分母取 `min(解码已进行时长, LIVE_WINDOW_MS)`：解码刚开始时用短窗口快速收敛
   * （500ms 预热后立即有读数），之后随解码时长平滑拉长到 5 秒，避免读数抖动。
   * 冷却期（首个正常 delta 起 `< MIN_LIVE_WINDOW_MS`）与无新 delta 超过
   * `LIVE_WINDOW_MS` 时一律返回 `null`。
   */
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
    const live = this.computeLiveRate(state, now);
    if (live == null) return;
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
