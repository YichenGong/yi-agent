/**
 * 实时预览台的会话级状态机（实验特性 `live_preview`）。
 *
 * 这一层只做「取数与状态」：URL 记忆、探测地址、时间轴拉取、快照追加、
 * checkout（倒带 / 回到 LIVE）、跳过节点、自动回放与热重载提示。渲染全部交给
 * `LivePreviewPanel`，纯逻辑（URL 校验、步进选择、视口预设）来自 `lib/preview`。
 *
 * 归属判据与 `useProcessState` 同一套：所有请求都以 `threadId` 为参数，回包回来
 * 时若会话已经切走则整包丢弃——否则上一条会话的时间轴会冒充当前这条。
 *
 * 所有 RPC 都**静默降级**：未连接、开关关着、后端尚未实现（`-32601`）都只是让
 * `steps` 为空、记一条 `error`，绝不在对话里抛红字。实验特性必须是「关掉即无感」。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ProcessInfo } from "../lib/protocol";
import type { RpcClient } from "../lib/rpc";
import {
  activeSteps,
  nextPlayableStep,
  validatePreviewUrl,
  type PreviewStep,
  type ViewportId,
} from "../lib/preview";
import { onPreviewSnapshotAdded, onPreviewTurnStarted } from "../lib/previewBus";

/** 回放步进间隔（毫秒）。三档固定值，不做自由输入。 */
export type PreviewIntervalMs = 2500 | 1500 | 800;

/** 从后台进程输出里探测到的一个本机地址。 */
export interface DetectedPreviewUrl {
  url: string;
  processId: string;
  processName: string;
}

/** 一次临时浮现的 `Hot Reload` 提示。`files` 为本步改动的文件。 */
export interface PreviewHotReloadToast {
  /** 触发它的步号；`-1` 表示「回到 LIVE」这类无步号的动作。 */
  step: number;
  files: string[];
}

export interface PreviewState {
  /** 当前会话已选定的预览地址（校验过的原串，可为空）。 */
  url: string;
  setUrl: (next: string) => void;
  /** 由后台进程的 `detected_urls` 派生，去重且只保留合法本机地址。 */
  detectedUrls: DetectedPreviewUrl[];
  /** 手动刷新：每次自增，面板据此给 iframe 换一个 cache-buster。 */
  reloadNonce: number;
  reload: () => void;
  /** LIVE 态收到新快照后是否自动刷新 iframe（回放 checkout 始终刷新）。 */
  autoReload: boolean;
  toggleAutoReload: () => void;
  viewport: ViewportId;
  setViewport: (next: ViewportId) => void;
  /** 演示加宽（由 `ThreadDetailPanel` 换算成 640px 的临时栏宽）。 */
  demoWide: boolean;
  toggleDemoWide: () => void;
  steps: PreviewStep[];
  checkoutStep: number | null;
  playing: boolean;
  play: () => void;
  pause: () => void;
  intervalMs: PreviewIntervalMs;
  setIntervalMs: (next: PreviewIntervalMs) => void;
  hotReloadToast: PreviewHotReloadToast | null;
  refreshTimeline: () => Promise<void>;
  checkout: (step: number | null) => Promise<void>;
  toggleSkipped: (step: number) => Promise<void>;
  onSnapshotAdded: (step: PreviewStep) => void;
  loading: boolean;
  error: string | null;
}

const STORAGE_PREFIX = "yi-agent.preview.url.";
const AUTO_RELOAD_STORAGE_PREFIX = "yi-agent.preview.autoReload.";
/** 落盘/还原后等待本地打包器重新产物的防抖延迟（ms）。 */
const AUTO_RELOAD_DELAY_MS = 180;

function readStoredUrl(threadId: string | null): string {
  if (threadId === null) return "";
  try {
    return globalThis.sessionStorage?.getItem(STORAGE_PREFIX + threadId) ?? "";
  } catch {
    // 隐私模式 / 无 sessionStorage：记忆能力降级，功能本身不受影响。
    return "";
  }
}

function writeStoredUrl(threadId: string | null, url: string): void {
  if (threadId === null) return;
  try {
    if (url === "") globalThis.sessionStorage?.removeItem(STORAGE_PREFIX + threadId);
    else globalThis.sessionStorage?.setItem(STORAGE_PREFIX + threadId, url);
  } catch {
    // 同上：写不进去只是记不住，不该让预览台报错。
  }
}

/**
 * 每条会话的自动刷新偏好。缺省为开：预览台的核心价值就是「改完就看到」，
 * 默认关等于把实验特性的一半能力藏起来。
 */
function readStoredAutoReload(threadId: string | null): boolean {
  if (threadId === null) return true;
  try {
    const raw = globalThis.sessionStorage?.getItem(
      AUTO_RELOAD_STORAGE_PREFIX + threadId,
    );
    if (raw === "0") return false;
    if (raw === "1") return true;
    return true;
  } catch {
    // 隐私模式 / 无 sessionStorage：按默认开启处理，功能本身不受影响。
    return true;
  }
}

function writeStoredAutoReload(threadId: string | null, enabled: boolean): void {
  if (threadId === null) return;
  try {
    globalThis.sessionStorage?.setItem(
      AUTO_RELOAD_STORAGE_PREFIX + threadId,
      enabled ? "1" : "0",
    );
  } catch {
    // 同上：记不住偏好只是降级，不该让预览台报错。
  }
}

/** 错误只保留一句可读文本；后端原始串直接展示，不另造一套文案。 */
function errorText(e: unknown): string {
  if (e instanceof Error) return e.message;
  if (typeof e === "string") return e;
  return String(e);
}

const byStep = (a: PreviewStep, b: PreviewStep) => a.step - b.step;

/**
 * 把后台进程的 `detected_urls` 摊平成下拉候选。
 *
 * 合法性仍走 `validatePreviewUrl`：后端已经只提取本机 HTTP，但前端不信任任何
 * 送达串（未来可能加别的探测源），非法项直接剔除而不是塞进 `<iframe src>`。
 */
export function detectedPreviewUrls(processes: ProcessInfo[]): DetectedPreviewUrl[] {
  const seen = new Set<string>();
  const out: DetectedPreviewUrl[] = [];
  for (const p of processes) {
    for (const raw of p.detected_urls ?? []) {
      const checked = validatePreviewUrl(raw);
      if (!checked.ok || seen.has(checked.url)) continue;
      seen.add(checked.url);
      out.push({
        url: checked.url,
        processId: p.process_id,
        processName: p.name ?? p.process_id,
      });
    }
  }
  return out;
}

export function usePreviewState({
  request,
  threadId,
  processes,
  enabled,
}: {
  /** 取当前的 RPC 客户端；未连接即 null（各动作据此静默返回）。 */
  request: () => RpcClient | null;
  /** 当前会话 id；`null` 时全部动作静默返回。 */
  threadId: string | null;
  /** 本会话的后台进程列表，用于派生探测地址。 */
  processes: ProcessInfo[];
  /** 实验开关。关着时不做任何请求，也不显示任何内容。 */
  enabled: boolean;
}): PreviewState {
  const [url, setUrlState] = useState("");
  const [reloadNonce, setReloadNonce] = useState(0);
  const [viewport, setViewport] = useState<ViewportId>("auto");
  const [demoWide, setDemoWide] = useState(false);
  const [steps, setSteps] = useState<PreviewStep[]>([]);
  const [checkoutStep, setCheckoutStep] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [intervalMs, setIntervalMs] = useState<PreviewIntervalMs>(1500);
  const [autoReload, setAutoReload] = useState<boolean>(() =>
    readStoredAutoReload(threadId),
  );
  const [hotReloadToast, setHotReloadToast] = useState<PreviewHotReloadToast | null>(
    null,
  );
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 所有回调都闭包只建一次（依赖只含 `request`），所以「当前会话 / 开关 / 步号」
  // 必须走 ref：读 state 会拿到建回调那一帧的旧值。
  const threadIdRef = useRef(threadId);
  threadIdRef.current = threadId;
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;
  const stepsRef = useRef(steps);
  stepsRef.current = steps;
  const checkoutRef = useRef(checkoutStep);
  checkoutRef.current = checkoutStep;
  const intervalRef = useRef(intervalMs);
  intervalRef.current = intervalMs;
  const autoReloadRef = useRef(autoReload);
  autoReloadRef.current = autoReload;
  /** 待触发的防抖刷新计时器；同一时刻最多一个。 */
  const reloadTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  /** `play()` 在尾部按下时置真：下一次 tick 从第一步（而非当前步）重放。 */
  const restartFromStartRef = useRef(false);

  const clearScheduledReload = useCallback(() => {
    if (reloadTimerRef.current !== null) {
      clearTimeout(reloadTimerRef.current);
      reloadTimerRef.current = null;
    }
  }, []);

  /**
   * 排一次「等打包器出新产物」后的 iframe 刷新。
   *
   * 不立刻换 cache-buster：checkout 刚写完文件，dev server 的 watch 还没重建完，
   * 立刻刷新拿到的仍是旧 bundle。180ms 内连续触发（回放连走两步、快照密集到达）
   * 只保留最后一次，避免刷新风暴。
   */
  const scheduleReload = useCallback(() => {
    clearScheduledReload();
    reloadTimerRef.current = setTimeout(() => {
      reloadTimerRef.current = null;
      setReloadNonce((n) => n + 1);
    }, AUTO_RELOAD_DELAY_MS);
  }, [clearScheduledReload]);

  const toggleAutoReload = useCallback(() => {
    // 立即回写 ref：同一批事件里连点两下时，第二次不能读到渲染前的旧值。
    const next = !autoReloadRef.current;
    autoReloadRef.current = next;
    writeStoredAutoReload(threadIdRef.current, next);
    setAutoReload(next);
  }, []);

  // 卸载时掐掉未触发的刷新，避免卸载后 setState。
  useEffect(() => clearScheduledReload, [clearScheduledReload]);

  const detectedUrls = useMemo(() => detectedPreviewUrls(processes), [processes]);

  // ── 会话切换：地址按会话记忆，时间轴/回放/提示一律清空 ───────────────────
  useEffect(() => {
    setUrlState(readStoredUrl(threadId));
    setAutoReload(readStoredAutoReload(threadId));
    setSteps([]);
    setCheckoutStep(null);
    setPlaying(false);
    setHotReloadToast(null);
    setError(null);
    clearScheduledReload();
    restartFromStartRef.current = false;
  }, [threadId, clearScheduledReload]);

  const setUrl = useCallback((next: string) => {
    setUrlState(next);
    writeStoredUrl(threadIdRef.current, next);
  }, []);

  /** 每条会话只自动挑选一次探测地址，避免用户手动清空后又被填回去。 */
  const autoPicked = useRef(new Set<string>());
  useEffect(() => {
    if (threadId === null || url !== "" || detectedUrls.length === 0) return;
    if (autoPicked.current.has(threadId)) return;
    autoPicked.current.add(threadId);
    setUrl(detectedUrls[0].url);
  }, [threadId, url, detectedUrls, setUrl]);

  const refreshTimeline = useCallback(async () => {
    const id = threadIdRef.current;
    const c = request();
    if (!enabledRef.current || id === null || !c) return;
    setLoading(true);
    try {
      const r = await c.request<{
        steps?: PreviewStep[];
        checkout_step?: number | null;
      }>("preview/timeline", { thread_id: id });
      if (threadIdRef.current !== id) return;
      setSteps((r.steps ?? []).slice().sort(byStep));
      setCheckoutStep(r.checkout_step ?? null);
      setError(null);
    } catch (e) {
      if (threadIdRef.current !== id) return;
      setError(errorText(e));
    } finally {
      if (threadIdRef.current === id) setLoading(false);
    }
  }, [request]);

  // 开关打开或换会话时拉一次时间轴（关着时后端根本不录制，拉也白拉）。
  useEffect(() => {
    if (!enabled || threadId === null) return;
    void refreshTimeline();
  }, [enabled, threadId, refreshTimeline]);

  useEffect(() => {
    if (!enabled) setPlaying(false);
  }, [enabled]);

  /**
   * 执行一次 checkout。返回是否成功——自动回放靠它判断「该继续还是停下」。
   *
   * 不做乐观更新：倒带是有副作用的写操作，步号要以服务端回包为准（它可能因为
   * 快照缺失被夹到相邻节点）。
   */
  const runCheckout = useCallback(
    async (step: number | null): Promise<boolean> => {
      const id = threadIdRef.current;
      const c = request();
      // 关掉开关后仍必须允许「回到 LIVE」（`step === null`）：App 的迁移效应正是
      // 在开关翻假之后调 `checkout(null)` 把工作区从历史快照还原——若这里一并拦掉，
      // 文件会永久卡在旧版本且没有入口还原。后端 `checkout` 对关着的开关同样
      // 「拒倒带、放行 LIVE」，前端必须与之一致。倒带到历史步号才要求开关为真。
      const wantsRewind = step !== null;
      if ((wantsRewind && !enabledRef.current) || id === null || !c) return false;
      try {
        const r = await c.request<{
          checkout_step?: number | null;
        }>("preview/checkout", { thread_id: id, step });
        if (threadIdRef.current !== id) return false;
        const landed = r.checkout_step ?? step;
        setCheckoutStep(landed);
        checkoutRef.current = landed;
        setError(null);
        scheduleReload();
        // 工作区文件被整体改写 → 本地 dev server 必然热重载：用同一颗提示胶囊
        // 把「文件变了」与「画面刷新了」在视觉上锚在一起（spec §4.1）。
        const files =
          step === null
            ? []
            : (stepsRef.current.find((s) => s.step === step)?.files ?? []);
        setHotReloadToast({ step: step ?? -1, files });
        return true;
      } catch (e) {
        if (threadIdRef.current !== id) return false;
        setError(errorText(e));
        return false;
      }
    },
    [request, scheduleReload],
  );

  /** 用户主动 checkout（点胶囊 / 拖进度条 / 回到 LIVE）：要先停下自动回放。 */
  const checkout = useCallback(
    async (step: number | null) => {
      setPlaying(false);
      await runCheckout(step);
    },
    [runCheckout],
  );

  const play = useCallback(() => {
    if (!enabledRef.current || stepsRef.current.length === 0) return;
    // 全是「跳过」时没有可回放的画面：不进播放态，否则播放键看起来按了却永远不动。
    if (activeSteps(stepsRef.current).length === 0) return;
    // 已经停在尾部（或从未开始）时，下一次 tick 从第一步重放。
    //
    // 不能在这里直接 `checkout(null)`：那是异步 RPC，播放 effect 的第一次 tick
    // 会带着旧的 `checkoutRef`（仍是尾部步号）先跑起来，判定「没有下一步」立刻
    // 停下——尾部重放永远不会发生。改用一个标志位把「从头」交给 tick。
    restartFromStartRef.current =
      nextPlayableStep(stepsRef.current, checkoutRef.current) === null;
    setPlaying(true);
  }, []);

  const pause = useCallback(() => {
    restartFromStartRef.current = false;
    setPlaying(false);
  }, []);

  /**
   * 自动回放：串行 `setTimeout` 而不是 `setInterval`。
   *
   * checkout 是一次 RPC，`setInterval` 会在网络慢时叠加请求、甚至让两个 checkout
   * 互相覆盖；串行则永远是「上一步落地 → 等间隔 → 下一步」。读到尾部可播放节点
   * 或某一步失败即停（失败不停会对着同一个步号无限重试）。
   */
  useEffect(() => {
    if (!playing) return;
    let cancelled = false;
    let timer: number | undefined;
    const tick = () => {
      if (cancelled) return;
      const current = restartFromStartRef.current ? null : checkoutRef.current;
      restartFromStartRef.current = false;
      const next = nextPlayableStep(stepsRef.current, current);
      if (next === null) {
        setPlaying(false);
        return;
      }
      void runCheckout(next).then((ok) => {
        if (cancelled) return;
        if (!ok) {
          setPlaying(false);
          return;
        }
        timer = window.setTimeout(tick, intervalRef.current);
      });
    };
    // 立即走第一步：按下播放就有画面变化，不必先干等一个间隔。
    timer = window.setTimeout(tick, 0);
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [playing, runCheckout]);

  /**
   * 热重载提示 700ms 自动消失。
   *
   * 依赖 toast 的**对象身份**：同一个步号被连续追加两次（AI 快速连写）也会各给
   * 一次完整显示时长，而不是第二次被前一次的计时器提前清掉。
   */
  useEffect(() => {
    if (hotReloadToast === null) return;
    const timer = window.setTimeout(() => setHotReloadToast(null), 700);
    return () => window.clearTimeout(timer);
  }, [hotReloadToast]);

  /**
   * 追加一个快照节点。
   *
   * 幂等：同一步号重复到达（重连重放 / 与 `preview/timeline` 的回包赛跑）只保留
   * 一份，避免胶囊条出现两个同样的序号。`skipped` 以已存在的为准——用户刚标的
   * 跳过不该被一帧旧快照覆盖。
   */
  const onSnapshotAdded = useCallback((step: PreviewStep) => {
    setSteps((prev) => {
      const existing = prev.find((s) => s.step === step.step);
      const merged = existing ? { ...step, skipped: existing.skipped } : step;
      return [...prev.filter((s) => s.step !== step.step), merged].sort(byStep);
    });
    setHotReloadToast({ step: step.step, files: step.files });
    // 只看 LIVE：回放停在历史快照上时，新快照不该把画面拽走（checkout 自己会刷新）。
    if (autoReloadRef.current && checkoutRef.current === null) scheduleReload();
  }, [scheduleReload]);

  /** 标记/取消跳过；乐观更新，失败回滚（跳过只是展示偏好，不该等一个 RTT）。 */
  const toggleSkipped = useCallback(
    async (step: number) => {
      const id = threadIdRef.current;
      const c = request();
      const current = stepsRef.current.find((s) => s.step === step);
      if (!enabledRef.current || id === null || !c || !current) return;
      const skipped = !current.skipped;
      const apply = (value: boolean) =>
        setSteps((prev) =>
          prev.map((s) => (s.step === step ? { ...s, skipped: value } : s)),
        );
      apply(skipped);
      try {
        await c.request("preview/setStepSkipped", {
          thread_id: id,
          step,
          skipped,
        });
      } catch (e) {
        if (threadIdRef.current !== id) return;
        apply(current.skipped);
        setError(errorText(e));
      }
    },
    [request],
  );

  // ── 通知 → 状态：`preview/snapshotAdded` 走进程内总线 ─────────────────────
  //
  // 路由只负责把帧广播出来（它不知道预览挂在哪），这里按会话过滤后追加节点。
  // 开关关着时不订阅：没有入口的画面不该在后台被喂数据。
  useEffect(() => {
    if (!enabled || threadId === null) return;
    return onPreviewSnapshotAdded((event) => {
      if (event.threadId !== threadId) return;
      onSnapshotAdded(event.step);
    });
  }, [enabled, threadId, onSnapshotAdded]);

  // ── 通知 → 状态：`turn/started` 退回 LIVE ─────────────────────────────────
  //
  // 轮次运行期间后端拒绝倒带。停在历史步号还继续自动回放，只会撞上一串
  // `invalid_params` 而画面不动——所以起轮时主动把状态机推回 LIVE：
  // 停播、清掉 checkout 步号（`checkoutRef` 同步清，否则下一次 tick 仍读旧步号）。
  //
  // 只认本会话：其它会话起轮与这里的画面无关。
  useEffect(() => {
    if (!enabled || threadId === null) return;
    return onPreviewTurnStarted((event) => {
      if (event.threadId !== threadId) return;
      setPlaying(false);
      checkoutRef.current = null;
      setCheckoutStep(null);
    });
  }, [enabled, threadId]);

  const reload = useCallback(() => setReloadNonce((n) => n + 1), []);
  const toggleDemoWide = useCallback(() => setDemoWide((v) => !v), []);

  return {
    url,
    setUrl,
    detectedUrls,
    reloadNonce,
    reload,
    autoReload,
    toggleAutoReload,
    viewport,
    setViewport,
    demoWide,
    toggleDemoWide,
    steps,
    checkoutStep,
    playing,
    play,
    pause,
    intervalMs,
    setIntervalMs,
    hotReloadToast,
    refreshTimeline,
    checkout,
    toggleSkipped,
    onSnapshotAdded,
    loading,
    error,
  };
}
