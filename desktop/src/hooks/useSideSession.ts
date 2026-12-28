import { useCallback, useRef, useState } from "react";
import type { RpcClient } from "../lib/rpc";
import { formatError } from "../lib/errorMessage";
import { t } from "../lib/i18n";
import type { Item } from "../lib/generated/Item";
import type { SideStatusWire } from "../lib/generated/SideStatusWire";
import type { SideUsageWire } from "../lib/generated/SideUsageWire";
import type { Notification } from "../lib/generated/Notification";

/**
 * 单活旁问会话的视图（spec §6.1）。
 *
 * 「单活」是本文件最核心的约束：桌面同一时刻只维护**一条**旁问。旧实现用
 * 三层（会话存储 + 同步控制器 + 退出协调器）维护「任意多条、按宿主/父分组」
 * 的旁问，代价是 5 秒 `pollTail` 轮询、对父会话调 `thread/subscribe` 覆写全局
 * 实时流、以及一套会把重入永久锁死的退出屏障。
 * 这里直接删掉那三层：服务端已经把通知**定向**发给 owner 连接
 * （`side/itemUpdated` / `side/turnCompleted` / `side/closed`），客户端只要按
 * `sideId` + `seq` 应用即可，不订阅、不轮询、不对账。
 */
export interface SideSession {
  sideId: string;
  parentId: string;
  /** 这条旁问挂在哪个宿主上（单活下就是发起时的槽位）。 */
  hostKey: string;
  status: SideStatusWire;
  /** 已应用的 item（按 `id` upsert，顺序 = 到达顺序）。 */
  items: Item[];
  /** 尚未提交的草稿。首问失败时回填成原问题，绝不吞掉。 */
  draft: string;
  usage: SideUsageWire;
  /** 这一轮是否在跑（`turnStart` 受理后置真，`turnCompleted` 置假）。 */
  running: boolean;
  /** 停止请求是否在途（`stop()` 置真，`alreadyIdle`/完成/失败/超时清掉）。 */
  stopping: boolean;
  /** 失败轮的说明（可被用户 dismiss）。 */
  error: { message: string; reason: string | null } | null;
  /** 中性提示（「正在回答」这类）。任何新动作或新一轮清掉。 */
  notice: string | null;
  /** 终态：收到 `side/closed` 后为真。真之后普通帧不得复活它。 */
  closed: boolean;
}

export interface ResolvedTarget {
  client: RpcClient;
  hostKey: string;
  /** `capabilities.side_conversation_v2`。 */
  supported: boolean;
  /** 握手 scope 非 Observe。 */
  canControl: boolean;
}

export interface UseSideSessionDeps {
  /** 解析当前槽位可用的连接与能力；`null` 表示还没连上。 */
  resolveTarget: () => ResolvedTarget | null;
  /** 当前父会话 id；`null` 表示还没有打开会话。 */
  parentId: string | null;
  /**
   * 单调递增的导航代数。切会话 / 切项目 / 切槽位时递增。`open()` 在途时若它变了，
   * 迟到的 open 回包必须立刻补发 `side/close({ sideId })` 并丢弃。
   */
  navRev: number;
  /** 首问 `turnStart` 失败时把原问题还给输入框。 */
  onRestoreDraft?: (question: string) => void;
  /** 服务端主动关闭（父被 clear/delete、开关关闭、owner 断连）时通知宿主退出。 */
  onClosed?: (reason: string) => void;
  /** 去重用的 requestId 生成器（测试注入稳定值）。 */
  newRequestId?: () => string;
}

export interface UseSideSession {
  /** 当前活旁问；`null` 表示在主视图。 */
  active: SideSession | null;
  /** 生命周期：`idle` → `opening`（open 在途）→ `open`（成功）。 */
  phase: "idle" | "opening" | "open";
  /** 打开阶段（还没建成会话）的失败原因。会话内失败在 `active.error`。 */
  error: string | null;
  /** 打开（可带首问）。返回是否受理。 */
  open: (question: string) => Promise<boolean>;
  /**
   * 提交一轮新问题。运行中拒绝并保留草稿；返回是否被服务端受理。
   *
   * `rawDraft` 是输入框里的原始草稿（带待发引用时与格式化后的 `text` 不同）；
   * 失败时仅在提交期间用户没有改动草稿的前提下恢复它，避免把 `> 引用` 灌回输入框。
   */
  submit: (text: string, rawDraft?: string) => Promise<boolean>;
  /** 停止当前轮（不销毁旁问）。 */
  stop: () => Promise<void>;
  /** 退出并销毁（`/back`、切会话、切项目、关开关、真正卸载统一走这里）。 */
  closeSide: (reason?: string) => void;
  /** 清掉失败横幅（打开阶段错误与会话内错误都清）。 */
  dismissError: () => void;
  /** 输入框草稿输入。 */
  setDraft: (text: string) => void;
  /** 路由一条 `side/*` 通知。调用方已完成命名空间判别。 */
  handleNotification: (n: Notification) => void;
}

function defaultRequestId(): string {
  const c = globalThis.crypto;
  if (c && typeof c.randomUUID === "function") return c.randomUUID();
  const hex = Math.random().toString(16).slice(2).padEnd(32, "0");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(12, 16)}-a${hex.slice(16, 20)}-${hex.slice(20, 32)}`;
}

/**
 * 一条旁问的完整生命周期（spec §6.1）。
 *
 * 只讲 4 个 RPC + 3 条定向通知，别的一概不碰：
 * - **绝不**调 `thread/subscribe`：旁问的帧由服务端定向发给本连接，订阅父会话
 *   会覆写全局实时流（D-P0-1）。
 * - **绝不**开定时器轮询：旧实现的 5 秒 `pollTail` 会在流式期间误判失步并拒发
 *   （D-P0-3）。
 * - `closeSide()` 立刻清本地状态，网络关闭异步且**不设**重入屏障（D-P0-2）。
 */
export function useSideSession(deps: UseSideSessionDeps): UseSideSession {
  const { resolveTarget, parentId, navRev, onRestoreDraft, onClosed } = deps;
  const newRequestId = deps.newRequestId ?? defaultRequestId;

  const [active, setActive] = useState<SideSession | null>(null);
  const [phase, setPhase] = useState<"idle" | "opening" | "open">("idle");
  const [openError, setOpenError] = useState<string | null>(null);

  /** 每次「离开或重新进入」都递增。在途回包要与它的快照比对。 */
  const rev = useRef(0);
  /** 同步 phase 镜像：避免连续两次快速 open() 读到旧闭包里的 `"idle"`。 */
  const phaseRef = useRef<"idle" | "opening" | "open">("idle");
  /** 已应用的最高 `seq`。 */
  const lastSeq = useRef(0);
  /** 当前轮的 turnId（`turnStart` 返回），供 stop 使用。 */
  const turnId = useRef<string | null>(null);
  /** `side/turnStart` 在途标记：防止用户双击发送两次。 */
  const submitting = useRef(false);
  /** 最新 navRev 的镜像：`open` 回包要与它比对。 */
  const navRevRef = useRef(navRev);
  navRevRef.current = navRev;
  /** 最新 active 的镜像：异步回调里读它而不依赖闭包快照。 */
  const activeRef = useRef(active);
  activeRef.current = active;

  const setPhaseSync = useCallback((next: "idle" | "opening" | "open") => {
    phaseRef.current = next;
    setPhase(next);
  }, []);

  const patch = useCallback((fn: (prev: SideSession) => SideSession) => {
    setActive((prev) => {
      if (prev === null) return prev;
      const next = fn(prev);
      activeRef.current = next;
      return next;
    });
  }, []);

  const reset = useCallback(() => {
    rev.current += 1;
    lastSeq.current = 0;
    turnId.current = null;
    submitting.current = false;
    activeRef.current = null;
    setActive(null);
    setPhaseSync("idle");
    setOpenError(null);
  }, [setPhaseSync]);

  const open = useCallback(
    async (question: string): Promise<boolean> => {
      // 单活：已经在或正在开就不重复开（读 ref 避免同帧并发两次 open）。
      if (activeRef.current !== null || phaseRef.current !== "idle") return false;

      const target = resolveTarget();
      if (target === null) {
        setOpenError(t("common.side.blocked.notConnected"));
        return false;
      }
      if (!target.supported) {
        setOpenError(t("common.side.blocked.unsupported"));
        return false;
      }
      if (!target.canControl) {
        // 单活模型下删掉了 Observe 旁观入口：只读设备不能发起旁问。
        setOpenError(t("common.side.blocked.readonlyOpen"));
        return false;
      }
      const parent = parentId;
      if (parent === null) {
        setOpenError(t("common.side.blocked.noParent"));
        return false;
      }

      rev.current += 1;
      const myRev = rev.current;
      const myNav = navRevRef.current;
      setPhaseSync("opening");
      setOpenError(null);

      let opened: {
        side_id: string;
        parent_thread_id: string;
        status: SideStatusWire;
        usage: SideUsageWire;
      };
      try {
        opened = await target.client.request("side/open", {
          parentThreadId: parent,
          requestId: newRequestId(),
        });
      } catch (e) {
        if (rev.current === myRev) {
          setPhaseSync("idle");
          setOpenError(formatError(e));
        }
        return false;
      }

      // 迟到回包保护：期间用户切了会话（navRev 变）或主动 close（rev 变），
      // 这条旁问已不属于当前视图。补发 close 销毁，绝不打进新视图。
      if (rev.current !== myRev || navRevRef.current !== myNav) {
        if (rev.current === myRev) {
          setPhaseSync("idle");
        }
        void target.client.request("side/close", { sideId: opened.side_id }).catch(() => {});
        return false;
      }

      lastSeq.current = 0;
      turnId.current = null;
      submitting.current = false;
      const openedSession: SideSession = {
        sideId: opened.side_id,
        parentId: opened.parent_thread_id ?? parent,
        hostKey: target.hostKey,
        status: opened.status,
        items: [],
        draft: "",
        usage: opened.usage,
        running: opened.status === "running",
        stopping: false,
        error: null,
        notice: null,
        closed: false,
      };
      activeRef.current = openedSession;
      setActive(openedSession);
      setPhaseSync("open");

      // 首问：open 成功后才发，失败把问题还回草稿，绝不吞。
      if (question.trim() !== "") {
        submitting.current = true;
        try {
          const res = await target.client.request<{ turn_id: string }>("side/turnStart", {
            sideId: opened.side_id,
            requestId: newRequestId(),
            text: question,
          });
          if (rev.current === myRev) {
            submitting.current = false;
            turnId.current = res.turn_id ?? null;
            patch((prev) => ({
              ...prev,
              running: true,
              stopping: false,
              status: "running",
              draft: "",
            }));
          }
        } catch (e) {
          if (rev.current === myRev) {
            submitting.current = false;
            const message = formatError(e);
            patch((prev) => ({
              ...prev,
              draft: question,
              running: false,
              error: { message, reason: null },
            }));
            onRestoreDraft?.(question);
          }
        }
      }
      return true;
    },
    [resolveTarget, parentId, newRequestId, patch, onRestoreDraft, setPhaseSync],
  );

  const submit = useCallback(
    async (text: string, rawDraft?: string): Promise<boolean> => {
      const current = activeRef.current;
      if (current === null) return false;
      if (current.running || submitting.current) {
        // 运行中（或首包在途）提交：保留草稿，说明为什么没发出去（spec §6.2）。
        patch((prev) => ({
          ...prev,
          notice: t("common.side.busy"),
        }));
        return false;
      }
      const target = resolveTarget();
      if (target === null) {
        patch((prev) => ({
          ...prev,
          error: { message: t("common.side.disconnectedCannotAsk"), reason: null },
        }));
        return false;
      }
      // 提交时的草稿快照：只有提交期间用户没有改动草稿（prev.draft 仍等于快照）
      // 才允许成功清稿 / 失败恢复。带引用时 `rawDraft` 是用户原问题，`text` 是
      // 格式化 payload —— 恢复草稿只能用 rawDraft，不能把 `> 引用` 灌回输入框。
      const draftSnapshot = rawDraft ?? text;
      const myRev = rev.current;
      submitting.current = true;
      try {
        const res = await target.client.request<{ turn_id: string }>("side/turnStart", {
          sideId: current.sideId,
          requestId: newRequestId(),
          text,
        });
        if (rev.current !== myRev) return false;
        submitting.current = false;
        turnId.current = res.turn_id ?? null;
        patch((prev) => ({
          ...prev,
          // 在途期间用户键入的新草稿不能被清掉。
          ...(prev.draft === draftSnapshot ? { draft: "" } : {}),
          running: true,
          stopping: false,
          status: "running",
          error: null,
          notice: null,
        }));
        return true;
      } catch (e) {
        if (rev.current !== myRev) return false;
        submitting.current = false;
        // 失败保留草稿与正文，用户可以改一改再发。恢复的是原始草稿（不是带引用
        // 的格式化 payload），且不覆盖在途新编辑。
        patch((prev) => ({
          ...prev,
          ...(prev.draft === draftSnapshot ? { draft: draftSnapshot } : {}),
          running: false,
          error: { message: formatError(e), reason: null },
        }));
        return false;
      }
    },
    [resolveTarget, newRequestId, patch],
  );

  const stop = useCallback(async (): Promise<void> => {
    const current = activeRef.current;
    if (current === null || !current.running || current.stopping) return;
    const target = resolveTarget();
    if (target === null) {
      patch((prev) => ({
        ...prev,
        error: { message: t("input.stopUnavailable"), reason: null },
      }));
      return;
    }
    // 记录这次 stop 所属的会话代数、旁问 id 与轮 id：回包或超时到达时，若
    // 用户已经进入新一轮或另一条旁问，迟到结果绝不能改写当前状态。
    const myRev = rev.current;
    const mySideId = current.sideId;
    const myTurnId = turnId.current;
    const isStale = () =>
      rev.current !== myRev ||
      activeRef.current?.sideId !== mySideId ||
      turnId.current !== myTurnId ||
      !activeRef.current?.running;
    // 同步镜像 stopping，避免同一 tick 的第二次点击读到未刷新的
    // `activeRef.current` 而重发一次请求。
    activeRef.current = { ...current, stopping: true };
    patch((prev) => (prev.stopping ? prev : { ...prev, stopping: true }));
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const timeout = new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error(t("input.stopTimeout"))),
          10_000,
        );
      });
      const resp = await Promise.race([
        target.client.request<{ ok?: boolean; alreadyIdle?: boolean }>(
          "side/turnInterrupt",
          {
            sideId: current.sideId,
            turnId: myTurnId ?? undefined,
          },
        ),
        timeout,
      ]);
      if (resp?.alreadyIdle) {
        if (isStale()) return;
        turnId.current = null;
        patch((prev) => ({
          ...prev,
          running: false,
          stopping: false,
          status: "idle",
        }));
      }
    } catch (e) {
      if (isStale()) return;
      patch((prev) => ({
        ...prev,
        stopping: false,
        error: { message: formatError(e), reason: null },
      }));
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }, [resolveTarget, patch]);

  const closeSide = useCallback(
    (reason?: string): void => {
      void reason;
      const current = activeRef.current;
      const target = resolveTarget();
      // 立即清本地状态、回到主视图、递增代数（使在途 open/turnStart 回包作废）。
      reset();
      if (current === null || target === null) {
        // 连接已断：本地已清，宿主侧断连会自动 close_for_owner。
        return;
      }
      void target.client
        .request<{ state: "closed" | "failed"; message?: string }>("side/close", {
          sideId: current.sideId,
        })
        .then((res) => {
          if (res?.state === "failed") {
            // 失败只留一条可关闭的提示，不再设阻塞重入的屏障（D-P0-2）。
            setOpenError(res.message ?? t("common.side.closeUnconfirmed"));
          }
        })
        .catch(() => {
          // 网络关闭失败同样不阻塞：本地已退回主视图。
        });
    },
    [resolveTarget, reset],
  );

  const dismissError = useCallback(() => {
    setOpenError(null);
    patch((prev) => (prev.error === null ? prev : { ...prev, error: null }));
  }, [patch]);

  const setDraft = useCallback(
    (text: string) => {
      patch((prev) => (prev.draft === text ? prev : { ...prev, draft: text }));
    },
    [patch],
  );

  const handleNotification = useCallback(
    (n: Notification) => {
      const current = activeRef.current;
      const params = n.params as Record<string, unknown>;
      switch (n.method) {
        case "side/itemUpdated": {
          const sideId = params.side_id as string;
          const seq = params.seq as number;
          const item = params.item as Item;
          if (current === null || sideId !== current.sideId || seq <= lastSeq.current) return;
          lastSeq.current = seq;
          patch((prev) => {
            if (prev.closed) return prev;
            const idx = prev.items.findIndex((it) => it.id === item.id);
            const items =
              idx === -1
                ? [...prev.items, item]
                : prev.items.map((it, i) => (i === idx ? item : it));
            return { ...prev, items };
          });
          return;
        }
        case "side/turnCompleted": {
          const sideId = params.side_id as string;
          if (current === null || sideId !== current.sideId) return;
          const seq = params.seq as number;
          const status = params.status as SideStatusWire;
          const usage = params.usage as SideUsageWire;
          const errorMessage = (params.error as string | undefined) ?? null;
          if (seq > lastSeq.current) lastSeq.current = seq;
          turnId.current = null;
          patch((prev) => {
            if (prev.closed) return prev;
            return {
              ...prev,
              running: false,
              stopping: false,
              status,
              usage,
              // 失败轮挂错误；成功轮清掉上一轮残留的错误横幅。
              error:
                errorMessage !== null
                  ? { message: errorMessage, reason: null }
                  : null,
              notice: null,
            };
          });
          return;
        }
        case "side/closed": {
          const sideId = params.side_id as string;
          const reason = (params.reason as string) ?? "closed";
          if (current === null || sideId !== current.sideId) return;
          reset();
          onClosed?.(reason);
          return;
        }
        default:
          return;
      }
    },
    [patch, reset, onClosed],
  );

  return {
    active,
    phase,
    error: openError,
    open,
    submit,
    stop,
    closeSide,
    dismissError,
    setDraft,
    handleNotification,
  };
}
