/**
 * 读看板的一次刷新。
 *
 * 几条约束：
 *
 * 1. `enabled === false` 时**一格请求都不发**，也不建定时器。
 * 2. 读失败不改成一个错误态——`unavailable` 本来就是正常状态（进程没起来、
 *    清单还没部署、开关关了），交给组件按 `reason` 分流文案。
 * 3. 看板是**用户点名打开**的一块常驻视图，所以启用后立即读一次、然后一直
 *    重读。用链式 `setTimeout`（本次应答回来后再预约下一次）而不是
 *    `setInterval`：请求变慢时不会堆叠出并发读取。
 * 4. 冷启动时把间隔缩短到 1 秒（`reason === "starting"`），其它状态回到
 *    常规间隔。固定 5 秒会让用户盯着空白白等好几秒。
 * 5. 板面已经出图之后，单次 `starting` / `busy` 不能把整页清空——那种闪屏比
 *    多等一秒难看得多。保留旧卡片，只给一条轻量提示（`syncNotice`）。
 * 6. 切换项目或关掉开关时**立即**清空 `payload` 与 `displayBoard`，绝不让上一个
 *    项目的卡片在新项目的板上闪一帧。
 * 7. `refresh()` 是给「界面刚做过一个会改板子的动作」用的：取消待定定时器、
 *    立刻读一次，然后照常重新计时。它与 `retryNow` 的区别在于**不带**
 *    `retry: true`（那是绕过后端自愈冷却的排障动作），也不碰 `retrying`。
 */

import { useCallback, useEffect, useRef, useState } from "react";

import type { RpcCall } from "../lib/rpcCall";

export type KanbanUnavailableReason =
  | "starting"
  | "not_running"
  | "busy"
  | "disabled"
  | "not_added"
  | "error";

export type KanbanBoardPayload =
  | {
      state: "unavailable";
      reason?: KanbanUnavailableReason;
      detail: string;
    }
  | { state: "ok"; board: unknown };

/** 保底态下顶部那条轻量提示的类型：分别是「启动中」与「同步慢」。 */
export type KanbanSyncNotice = "starting" | "busy" | null;

const DEFAULT_INTERVAL_MS = 5000;
/** 冷启动期间缩短到这个间隔，让 1–2 秒内就能出图。 */
const STARTING_INTERVAL_MS = 1000;
/**
 * 允许连续几次「暂时性不可用」还继续顶着旧卡片。
 *
 * 一次重启、一次超时都属正常抖动，超过两次才判定为真的不可用——那时再切回
 * 完整状态视图，否则用户会以为看板永远停在旧数据上。
 */
const FALLBACK_LIMIT = 2;

export function useKanbanBoard({
  enabled,
  call,
  intervalMs = DEFAULT_INTERVAL_MS,
  project,
}: {
  enabled: boolean;
  call: RpcCall;
  intervalMs?: number;
  /**
   * 读哪个项目的看板。
   *
   * 看板是**项目级**的：卡片、supervisor 清单、查询 socket 全部在
   * `<项目>/.yi-agent/` 下。不传就等于「宿主自己的目录」——桌面 sidecar 跑在
   * 用户主目录，那里没有清单，于是永远 unavailable。项目级视图必须传。
   */
  project?: string | null;
}) {
  const [payload, setPayload] = useState<KanbanBoardPayload | null>(null);
  /** 实际拿去渲染的板面：可能是上一次 `ok` 的保底旧板。 */
  const [displayBoard, setDisplayBoard] = useState<unknown>(null);
  const [syncNotice, setSyncNotice] = useState<KanbanSyncNotice>(null);
  const [retrying, setRetrying] = useState(false);

  // `call` 的引用每次渲染都可能变；存进 ref，免得它成为 effect 依赖而反复重连。
  const callRef = useRef(call);
  callRef.current = call;
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;

  /** 最近一次成功读到的板，只在当前 `project` 绑定下有效。 */
  const lastOkBoardRef = useRef<unknown>(null);
  /** 当前绑定下连续收到「暂时性不可用」的次数。 */
  const consecutiveUnavailableRef = useRef(0);
  /**
   * 绑定代数。每次切换项目 / 开关都自增，在途请求回来时代数对不上就丢弃，
   * 防止旧项目的应答把新项目的板覆盖掉。
   */
  const generationRef = useRef(0);
  /** 当前生效的读取函数，供 `retryNow` 在渲染回调里立即调用。 */
  const activeRunRef = useRef<((retry: boolean) => Promise<void>) | null>(null);

  const boundProjectRef = useRef<string | null>(project ?? null);
  const boundEnabledRef = useRef(enabled);

  // 绑定变化时在**渲染期**就把状态清干净：`useEffect` 要等提交后才跑，中间那一帧
  // 会显示上一个项目的卡片。React 允许在渲染期对自身 state 做这种条件修正。
  if (
    (project ?? null) !== boundProjectRef.current ||
    enabled !== boundEnabledRef.current
  ) {
    boundProjectRef.current = project ?? null;
    boundEnabledRef.current = enabled;
    generationRef.current += 1;
    lastOkBoardRef.current = null;
    consecutiveUnavailableRef.current = 0;
    setPayload(null);
    setDisplayBoard(null);
    setSyncNotice(null);
    setRetrying(false);
  }

  useEffect(() => {
    if (!enabled) return;

    // 新的绑定从干净状态开始（渲染期已清过，这里兜住 StrictMode 双跑等情形）。
    const generation = ++generationRef.current;
    lastOkBoardRef.current = null;
    consecutiveUnavailableRef.current = 0;
    setPayload(null);
    setDisplayBoard(null);
    setSyncNotice(null);

    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const alive = () => !disposed && generation === generationRef.current;

    function apply(next: KanbanBoardPayload) {
      if (!alive()) return;
      setPayload(next);

      let delay = intervalMs;
      if (next.state === "ok") {
        lastOkBoardRef.current = next.board;
        consecutiveUnavailableRef.current = 0;
        setDisplayBoard(next.board);
        setSyncNotice(null);
      } else {
        const transient = next.reason === "starting" || next.reason === "busy";
        consecutiveUnavailableRef.current = transient
          ? consecutiveUnavailableRef.current + 1
          : 0;
        const keepFallback =
          transient &&
          lastOkBoardRef.current !== null &&
          consecutiveUnavailableRef.current <= FALLBACK_LIMIT;
        if (keepFallback) {
          // 抖动期间保持旧板面，只提示；不做整页清空。
          setDisplayBoard(lastOkBoardRef.current);
          setSyncNotice(next.reason as "starting" | "busy");
        } else {
          // 真不可用（或抖动超阈值）：退出保底态，别拿旧卡片骗人。
          lastOkBoardRef.current = null;
          setDisplayBoard(null);
          setSyncNotice(null);
        }
        // 只有冷启动才值得 1 秒一问。
        if (next.reason === "starting") delay = STARTING_INTERVAL_MS;
      }

      schedule(delay);
    }

    function schedule(delay: number) {
      if (!alive()) return;
      if (timer !== null) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = null;
        void run(false);
      }, delay);
    }

    async function run(retry: boolean) {
      if (!alive()) return;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      const params = retry
        ? project
          ? { project, retry: true }
          : { retry: true }
        : project
          ? { project }
          : {};
      try {
        const next = (await callRef.current(
          "kanban/board",
          params,
        )) as KanbanBoardPayload;
        apply(next);
      } catch {
        // 传输层错误也按「不可用」处理：对用户而言与看板没起来是一回事。
        apply({ state: "unavailable", reason: "error", detail: "rpc failed" });
      } finally {
        if (retry && alive()) setRetrying(false);
      }
    }

    activeRunRef.current = run;
    void run(false);

    return () => {
      disposed = true;
      if (timer !== null) clearTimeout(timer);
      if (activeRunRef.current === run) activeRunRef.current = null;
    };
  }, [enabled, project, intervalMs]);

  /**
   * 手动重试：立刻取消待定定时器，发一次带 `retry: true` 的请求，让后端绕过
   * 自愈冷却（`force_retry`）。点击期间 `retrying` 为真，供按钮置灰。
   */
  const retryNow = useCallback(() => {
    if (!enabledRef.current) return;
    const run = activeRunRef.current;
    if (!run) return;
    setRetrying(true);
    void run(true);
  }, []);

  /**
   * 立即重读一次（不带 `retry: true`）。
   *
   * 用在「刚刚提交了一个会改板子的动作」之后：`run(false)` 会先取消待定定时器
   * 再发请求，应答回来后照常排下一轮，所以不会因为手动刷新而多出并发读取。
   * 它不表示「重新连接」，因此不碰 `retrying`——那是重试按钮的置灰状态。
   */
  const refresh = useCallback(() => {
    if (!enabledRef.current) return;
    const run = activeRunRef.current;
    if (!run) return;
    void run(false);
  }, []);

  return { payload, displayBoard, syncNotice, retrying, retryNow, refresh };
}
