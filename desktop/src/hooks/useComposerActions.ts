/**
 * `App.tsx` 的「输入框动作」编排：发送、斜杠命令、压缩、附件选择、中断。
 *
 * 从 `App` 原样搬出，函数体逐字不变。它们的共同点是都**以当前会话为中心**：
 * 取 `store.currentId`、往该会话的 store 视图上写、失败时把错误摆到同一处。
 * 收在一起以后，「发送前要过哪几道门」与「命令在什么时候允许执行」不必跨几百行
 * 去对照。
 *
 * 依赖整体注入：它们全是 `App` 的闭包（refs、store、sess 句柄、若干辅助函数），
 * 漏接会被 tsc 直接报出来。`runCompact` / `handleRetryCompact` 的 `useCallback`
 * 依赖数组与搬移前一致：它们作为回调传进 `ChatView`，每次渲染换身份会击穿
 * `ChatItem` 的 memo。
 */
import type {
  ConnectionContext,
  ContentCacheLedger,
  SelectionLedger,
} from "./appLedgers";
import { useCallback, useEffect, useState } from "react";

import {
  ATTACHMENT_EXTENSIONS,
  attachmentProblem,
  fileNameOf,
  imageAttachmentProblem,
  imageSizeProblem,
  IMAGE_EXTENSIONS,
  pendingKindFromPath,
  type PendingAttachment,
} from "../lib/attachmentLimits";
import { configReadParams } from "../lib/configRequest";
import { formatActivationError, formatError } from "../lib/errorMessage";
import { pickImageFiles } from "../lib/imagePicker";
import { isHeic, uploadImage } from "../lib/imageUpload";
import type { RpcCall } from "../lib/rpcCall";
import { superpowersInstallPrompt } from "../lib/kanbanGuide";
import { draftLinksToWire, type DraftInlineLink } from "../lib/inlineLinks";
import { DRAFT_ATTACHMENT_KEY, draftSlot, type DraftThread } from "../lib/draftThread";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { PendingQuote } from "../lib/textQuoteAnchor";
import { listModels } from "../lib/models";
import type { NewThreadDefaults } from "../lib/newThreadDefaults";
import type { ThreadStartOptions } from "../lib/threadStart";
import { isRemoteClient, isTauriRuntime } from "../lib/platform";
import type {
  ThreadCompactResult,
  ThreadContextStatus,
} from "../lib/protocol";
import type { CompactStats } from "../lib/session";
import { canRunSlashDuringTurn, SLASH_COMMANDS } from "../lib/slash";
import type { ThreadView } from "../lib/threadStore";
import type { RpcClient } from "../lib/rpc";
import { buildUsageReport } from "../lib/usageCommand";
import {
  buildContextAnchor,
  buildSendInputParams,
  createOptimisticSendState,
  pendingQuotesToWire,
  reconcileDraftModelAndEffort,
  rollbackOptimisticSend,
  selectSendMethod,
  validateSendConnectionGate,
  validateSendContentGate,
  waitForPendingActivation,
  type SendGate,
  type SendInputParams,
} from "../lib/composerSendHelpers";

/** `turn/interrupt` 的请求级超时：连接半开时不能让按钮永远停在 stopping。 */
const STOP_REQUEST_TIMEOUT_MS = 10_000;

/**
 * `-32013` means `turn/interject` arrived with no turn running; `-32012` means
 * `turn/start` arrived while one was. Both say "the other method was the right
 * one" — the server resolves the disagreement, so the code is read from the raw
 * rejection (`formatError` would drop it).
 */
function sendMethodMismatchCode(e: unknown): number | null {
  const code = (e as { code?: unknown } | null)?.code;
  return code === -32013 || code === -32012 ? code : null;
}

/**
 * 会话是否正忙、不能接受 `/compact`（无论首次还是重试）。
 *
 * `runCompact` 内部拦截门与 `<ChatView compactRetryDisabled>` 共用这一条判据，
 * 保证「门会静默拒绝时，按钮必然同步置灰」——两份手写谓词一旦分叉就会留下
 * 点下去毫无反馈的死按钮。
 */
export function isCompactBlockedByTurn(view: ThreadView): boolean {
  return (
    view.session.turnActive ||
    view.status === "running" ||
    view.status === "awaiting_approval"
  );
}

/**
 * `thread/compact` 响应里的量化对比，**只在四个字段全都是非负有限数**时返回。
 *
 * 老服务端不返回这些字段（全部 `undefined`），或某个版本只回了一部分。此时返回
 * `undefined` 让卡片走「已完成历史摘要整理」的无数字降级形态——绝不把
 * `undefined` / `NaN` 当数字用（那会渲染出 `NaN → NaN`、`NaN%`）。
 */
function extractCompactStats(r: ThreadCompactResult): CompactStats | undefined {
  const { beforeMessages, afterMessages, beforeTokens, afterTokens } = r;
  const ok = [beforeMessages, afterMessages, beforeTokens, afterTokens].every(
    (v) => typeof v === "number" && Number.isFinite(v) && v >= 0,
  );
  return ok
    ? {
        beforeMessages: beforeMessages as number,
        afterMessages: afterMessages as number,
        beforeTokens: beforeTokens as number,
        afterTokens: afterTokens as number,
      }
    : undefined;
}

/**
 * 发送的内部选项。只给 hook 内部（草稿态交接）用，**不**暴露在
 * `ComposerActions["send"]` 的公开签名上。
 */
type SendInternalOpts = {
  /**
   * 失败回滚时，即使本次没有做乐观清稿，也把文本/链接/附件恢复到目标
   * 会话（仅当该会话草稿与待发附件仍为空时）。草稿态 `newThread` 成功后
   * 直接发新会话的路径靠它保住「失败可重试」契约。
   */
  restoreDraftOnFailure?: boolean;
  /**
   * 草稿态交接的引用快照：草稿桶里的引用在 `newThread` 成功后随 `clearDraft`
   * 清空，但本转发必须把它们带进新会话的首条消息；失败回滚才用得到它们。
   */
  quotesOverride?: PendingQuote[];
};

/**
 * `useComposerActions` 的依赖 = 三份领域账本的窄切片 + 本 hook 专属的渲染
 * 快照/App 闭包。
 */
export interface ComposerActionsDeps
  extends Pick<
      ConnectionContext,
      "clientRef" | "store" | "listSyncedRef" | "tr"
    >,
    Pick<
      SelectionLedger,
      "warm" | "inFlightResume" | "pendingResumes" | "selectionRevision"
    >,
    Pick<ContentCacheLedger, "cachedAt" | "deleteCachedContent"> {
  /** 连接状态（桌面端本地模式下用它判断是否已连上侧车）。 */
  status: string;
  offline: boolean;
  /** 远端移动端：斜杠命令在回合运行中的限制只对桌面生效。 */
  isMobile: boolean;
  /**
   * 轻量激活的**最新**实现。传 ref 而不是函数本身：`runCompact` 被 `useCallback`
   * 固定在 `[store]` 上，闭包捕获的函数会被冻在首次渲染那一版；搬移前读的也是
   * ref，逐字照搬才不会读到陈旧实现。
   */
  ensureRuntimeActiveRef: { current: (id: string) => Promise<boolean> };
  /** 当前渲染的实现；`send` 每次渲染重建，直接引用与搬移前一致。 */
  ensureRuntimeActive: (id: string) => Promise<boolean>;
  selectThread: (
    id: string,
    opts?: { reveal?: boolean; forceResume?: boolean },
  ) => Promise<unknown>;
  /** 旁支会话句柄；`active !== null` 表示侧栏正开着一条旁支。 */
  sideSessionRef: { current: { active: unknown } };
  pending: Record<string, PendingAttachment[]>;
  setPending: (
    update: (
      prev: Record<string, PendingAttachment[]>,
    ) => Record<string, PendingAttachment[]>,
  ) => void;
  /** 当前线程（或草稿键）的待发引用附件。 */
  pendingQuotes: Record<string, PendingQuote[]>;
  setPendingQuotes: (
    update: (
      prev: Record<string, PendingQuote[]>,
    ) => Record<string, PendingQuote[]>,
  ) => void;
  sess: { refreshThreads: (slot?: Slot) => Promise<unknown> };
  /**
   * 当前活动槽位的 ref。发送 / 建会话前捕获 `targetSlot`，RPC 飞行期间用户
   * 切到别的槽位时，成功后的列表刷新仍指向真正发生变更的槽位。
   */
  activeSlotRef?: { current: Slot };
  newThread: (input?: string | ThreadStartOptions) => Promise<string | null>;
  kanbanProject: string | null;
  current: ThreadView | null;
  markKanbanGuideSeen: () => void;
  setKanbanGuideOpen: (open: boolean) => void;
  /** 转发到当前活动 client 的 RPC 接缝（图片上传走 `image/upload`）。 */
  rpcCall: RpcCall;
  maybePrewarmRuntime: (id: string) => void;
  /** 当前草稿态（null = 不在草稿态）。草稿提交、附件归属都据它分流。 */
  draftThread?: DraftThread | null;
  /** 草稿提交时若 cwd 为 null：唤起目录选择并返回选中路径（取消为 null）。 */
  ensureDraftCwd?: (slot?: Slot) => Promise<string | null>;
  /** 确保某槽位已连接（远端草稿提交前先建连）；返回该槽位 client 或 null。 */
  ensureSlotConnected?: (slot: Slot) => Promise<unknown>;
  /** 记录新建会话默认配置记忆（草稿提交/切模型清理时用）。 */
  persistNewThreadDefaults?: (patch: Partial<NewThreadDefaults>) => void;
  /** 更新草稿对象（如提交时补上选定目录，失败后草稿仍保留该目录）。 */
  updateDraft?: (updater: (draft: DraftThread) => DraftThread) => void;
  /** 退出草稿态（清 draftThread + __draft__ 附件）。 */
  clearDraft?: () => void;
  /** 写/清草稿态错误提示（SessionErrorBanner）。 */
  setDraftError?: (msg: string | null) => void;
  /**
   * `persistent_mode` 实验开关（`null` = 还没读到 → 按关处理，fail-closed）。
   *
   * 关着时 `/persistent` 拒绝受理并发一条明确提示：需先在设置 → 实验功能中开启。
   * 它只在展示层（补全/帮助）经 `slash.ts` 的模块级门控隐藏，直接输入仍需给出
   * 可解释的反馈，所以这里必须拿到权威值。
   */
  persistentModeFlagEnabled: boolean | null;
  /**
   * 用户亲手往某会话发了消息：清掉跨端熔断计数（spec §6.4）。
   *
   * 熔断暂停的是**自动**投递，用户介入后计数就该从零开始——不清的话，一次被
   * 拦下的对轰会在接下来整个进程生命周期里永久锁死这一对会话。
   * 缺省（单测夹具）不做事。
   */
  onPeerRelayThreadReset?: (threadId: string, slot?: Slot) => void;
}

export interface ComposerActions {
  send: (
    text: string,
    threadIdOverride?: string,
    draftLinks?: DraftInlineLink[],
    attachmentsOverride?: PendingAttachment[],
  ) => Promise<boolean>;
  onSlashCommand: (name: string, args: string | null) => Promise<boolean>;
  runCompact: (
    id: string,
    opts?: { submittedDraft?: string; retryNoticeId?: string },
  ) => Promise<boolean>;
  handleRetryCompact: (noticeId: string) => void;
  pickIntoSession: () => Promise<void>;
  pickImagesOnRemote: () => Promise<void>;
  pickAttachments: () => Promise<void>;
  removePendingAttachment: (path: string) => void;
  addPendingAttachments: (items: PendingAttachment[]) => void;
  installSuperpowers: () => Promise<void>;
  /** 中断在跑的回合（`App` 里原名 `interrupt`）。 */
  stopTurn: () => void;
  /** 当前会话的停止请求是否在途。 */
  stopping: boolean;
}

export function useComposerActions(deps: ComposerActionsDeps): ComposerActions {
  const {
    clientRef,
    store,
    status,
    offline,
    isMobile,
    listSyncedRef,
    ensureRuntimeActive,
    ensureRuntimeActiveRef,
    selectThread,
    pendingResumes,
    selectionRevision,
    sideSessionRef,
    warm,
    inFlightResume,
    cachedAt,
    deleteCachedContent,
    pending,
    setPending,
    pendingQuotes,
    setPendingQuotes,
    sess,
    activeSlotRef,
    newThread,
    kanbanProject,
    current,
    markKanbanGuideSeen,
    setKanbanGuideOpen,
    rpcCall,
    maybePrewarmRuntime,
    tr,
    draftThread = null,
    ensureDraftCwd,
    ensureSlotConnected,
    persistNewThreadDefaults,
    updateDraft,
    clearDraft,
    setDraftError = () => {},
    persistentModeFlagEnabled,
    onPeerRelayThreadReset,
  } = deps;
  /** 写错误：草稿态走 draft error，不往 fake id 写 `setSessionError`。 */
  const reportError = (targetId: string | null, msg: string | null): void => {
    if (targetId === DRAFT_ATTACHMENT_KEY) setDraftError(msg);
    else if (targetId !== null) store.setSessionError(targetId, msg);
  };
  /** 附件归属：草稿态进专用键，否则进当前会话。 */
  const attachmentTarget = (): string | null =>
    draftThread !== null ? DRAFT_ATTACHMENT_KEY : store.currentId;

  /**
   * 执行一次 `/compact`，并把**同一张卡片**从 `running` 就地演进到终态。
   *
   * `onSlashCommand` 的首次调用与失败卡上的「重试」共用这一条路径：
   * - `submittedDraft` 只在首次调用给：受理即刻清稿（重试时输入框可能已有用户
   *   正在草拟的新内容，绝不能清）。
   * - `retryNoticeId` 只在重试时给：复用那张旧卡，而不是在下面再插一张。
   *
   * 返回 `true` 仅代表「压缩已被受理」。注意**受理与结果无关**：解构后无论
   * `compacted` / `not_reduced` / `failed`，走的是卡片上的终态而不是返回值——
   * `onSlashCommand` 早退即委托本函数，所以共享末尾的「accepted 就清稿」不会
   * 二次执行（那会清掉用户在压缩期间新敲的草稿）。
   */
  const runCompact = useCallback(
    async (
      id: string,
      opts?: { submittedDraft?: string; retryNoticeId?: string },
    ): Promise<boolean> => {
      const c = clientRef.current;
      if (!c) return false;
      const view = store.peek(id);
      if (!view) return false;
      if (view.compacting) return false;
      const session = view.session;
      const retryId = opts?.retryNoticeId;
      const isRetry = retryId !== undefined;

      // 压缩要动服务端正在跑的上下文：运行中/待审批时拒绝，提示与其它命令同款。
      if (isCompactBlockedByTurn(view)) {
        if (!isRetry) {
          store.mutateSession(id, (sess2) => {
            sess2.notice(tr("app.compactBusy"));
          });
        }
        return false;
      }

      // 远端冷会话先轻量激活：只读态直接发会被 -32011 拒。失败时的收尾与首次
      // 调用不同——重试必须把旧卡切成 `failed`，否则那颗按钮会永远停在「重试」上，
      // 看不出这一趟已经结束。
      if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id))) {
        if (retryId !== undefined) {
          const startedAt = Date.now();
          session.updateNoticeBody(retryId, {
            kind: "compact",
            phase: "failed",
            startedAt,
            finishedAt: startedAt,
            error: tr("app.compactNotReady"),
          });
        } else {
          store.mutateSession(id, (sess2) => {
            sess2.notice(tr("app.compactNotReady"));
          });
        }
        // 重试路径就地改了旧卡，也要让订阅者看到。
        if (isRetry) store.mutateSession(id, () => {});
        return false;
      }

      // 受理即刻清稿。放在请求**之前**：一次压缩可能挂十几秒，让 /compact 文本
      // 一直躺在输入框里像还没发出去。仍按「正文与提交时一致」判定，期间用户
      // 敲的新草稿（哪怕就是刚清空后重新输入）不会被这里误清。
      if (
        opts?.submittedDraft !== undefined &&
        store.peek(id)?.draft === opts.submittedDraft
      ) {
        store.setDraft(id, "");
      }

      const startedAt = Date.now();
      const running = { kind: "compact", phase: "running", startedAt } as const;
      // 重试优先复用旧卡：`updateNoticeBody` 返回 `false` 说明那张卡已不存在
      // （压缩期间被 `/clear` 清掉了），此时退回新插一张，别让重试「点下去没反应」。
      const reused =
        retryId !== undefined ? session.updateNoticeBody(retryId, running) : false;
      const cardId =
        reused && retryId !== undefined ? retryId : session.noticeBody(running);
      // 先渲染再等：running 卡与「压缩中…」按钮必须在请求回包前就上屏。
      store.mutateThread(id, (v2) => {
        v2.compacting = true;
      });

      try {
        const r = await c.request<ThreadCompactResult>("thread/compact", {
          threadId: id,
        });
        const finishedAt = Date.now();
        if (r.status === "compacted") {
          // 压缩会重写历史，旧的 `oldestItemId` 锚点已失效，必须重置分页状态。
          store.resetPagination(id);
          session.updateNoticeBody(cardId, {
            kind: "compact",
            phase: "compacted",
            startedAt,
            finishedAt,
            stats: extractCompactStats(r),
          });
        } else if (r.status === "not_reduced") {
          // 历史太短不是错误：中性完成态，不置红。
          session.updateNoticeBody(cardId, {
            kind: "compact",
            phase: "not_reduced",
            startedAt,
            finishedAt,
          });
        } else {
          session.updateNoticeBody(cardId, {
            kind: "compact",
            phase: "failed",
            startedAt,
            finishedAt,
            error: r.error ?? tr("app.unknownResult"),
          });
        }
      } catch (e) {
        session.updateNoticeBody(cardId, {
          kind: "compact",
          phase: "failed",
          startedAt,
          finishedAt: Date.now(),
          error: formatError(e),
        });
      } finally {
        // 解锁放到最后，且**不**在这里清稿：草稿已在上面的受理点按提交时正文
        // 精确清过一次，收尾再清会误伤压缩期间新敲的内容。
        // 先 `peek` 再写：压缩期间会话可能已被删（`store.drop`），`setCompacting`
        // 内部走 `view()` 会把一条幽灵视图重新建出来。
        if (store.peek(id)) store.setCompacting(id, false);
      }
      return true;
    },
    [store],
  );

  /**
   * 失败卡上的「重试」：按**当前**会话解析 id 再走同一条 `runCompact`，并把那张
   * 卡的 notice id 传进去，让它原地切回 `running`，而不是另起一张。
   */
  const handleRetryCompact = useCallback(
    (noticeId: string) => {
      const id = store.currentId;
      if (!id) return;
      void runCompact(id, { retryNoticeId: noticeId });
    },
    // `runCompact` 自身的依赖只剩稳定的 `store`，所以这里也能保持稳定：传进
    // `ChatView` 的回调不能每次渲染换身份，否则会击穿 `ChatItem` 的 memo。
    [store, runCompact],
  );

  /**
   * Run a slash command. Commands never reach the agent: their output is a
   * `notice` on the current session, mirroring the TUI's Separator cells.
   */
  const onSlashCommand = async (name: string, args: string | null): Promise<boolean> => {
    const id = store.currentId;
    const c = clientRef.current;
    if (!id) {
      if (!draftThread) return false;
      if (name === "persistent") {
        if (persistentModeFlagEnabled !== true) {
          setDraftError(tr("app.persistentFlagOff"));
          return false;
        }
        const rawArg = (args ?? "").trim().toLowerCase();
        let want: boolean;
        if (rawArg === "") {
          want = !(draftThread.persistentMode === true);
        } else if (rawArg === "on") {
          want = true;
        } else if (rawArg === "off") {
          want = false;
        } else {
          setDraftError(tr("app.persistentInvalidArg"));
          return false;
        }
        setDraftError(null);
        updateDraft?.((d) => ({ ...d, persistentMode: want }));
        return true;
      }
      setDraftError(tr("app.draftSlashNeedsMessage", { name }));
      return false;
    }
    if (!c) return false;
    const view = store.view(id);
    const session = view.session;
    const submittedDraft = view.draft;
    const known = SLASH_COMMANDS.some(command => command.name === name);
    if (known && !isMobile &&
        (session.turnActive || view.status === "running" || view.status === "awaiting_approval") &&
        !canRunSlashDuringTurn(name)) {
      store.mutateSession(id, (sess2) => {
        sess2.notice(tr("app.slashBusy", { name }));
      });
      return false;
    }
    let accepted = true;
    switch (name) {
      case "help":
        // 目录/详情由 `HelpCard` 呈现；`text` 留空，卡片就是输出。
        session.noticeBody({ kind: "help", target: args, error: null });
        break;
      case "usage": {
        const u = session.usage;
        if (!u) {
          session.notice(tr("app.noUsageYet"));
          break;
        }
        // 上下文上限按**当前会话**取（与 `/config` 同一条路）：进程级快照的
        // compact_threshold 来自 sidecar 启动配置，与这个会话实际生效的模型无关。
        let threshold: number | null = null;
        try {
          const cfg = await c.request<Record<string, unknown>>(
            "config/read",
            configReadParams(id),
          );
          const v = cfg.compact_threshold;
          threshold = typeof v === "number" && v > 0 ? v : null;
        } catch {
          // 读配置失败不该吞掉用量：分母未知就只显示 token 数。
        }
        // 累计值是 `/usage` 的主体；没有（老服务端）时报告内部退回快照并改标题。
        // subagent 用量单独成组：它与主会话是两笔账，混在一起看不出谁花得多。
        session.noticeBody({
          kind: "usage",
          report: buildUsageReport(
            u,
            session.usageTotals,
            session.subagentTotals,
            {
              compactThreshold: threshold,
            },
          ),
        });
        break;
      }
      case "config":
        try {
          // 传当前会话 id：进程级快照的 workdir/model/provider 与会话无关。
          const cfg = await c.request<Record<string, unknown>>(
            "config/read",
            configReadParams(id),
          );
          session.noticeBody({ kind: "config", data: cfg, error: null });
        } catch (e) {
          accepted = false;
          session.noticeBody({
            kind: "config",
            data: null,
            error: formatError(e),
          });
        }
        break;
      case "context":
        // 纯只读快照：turn 运行中也能查（`availableDuringTurn: true`）。与 `/config`
        // 同一套错误语义：读失败把 `formatError` 塞进卡片，不算命令被拒。
        try {
          const data = await c.request<ThreadContextStatus>("thread/context/read", {
            threadId: id,
          });
          session.noticeBody({ kind: "context", data, error: null });
        } catch (e) {
          accepted = false;
          session.noticeBody({
            kind: "context",
            data: null,
            error: formatError(e),
          });
        }
        break;
      case "fork": {
        // Capture the optional seed before the first await. Accepted-command
        // cleanup below is tied to the source id, not the fork's new thread.
        const seed = args;
        // 发包前捕获槽位：fork 的列表刷新必须落在发起 fork 的那台服务器上。
        const targetSlot = activeSlotRef?.current;
        let newId: string;
        try {
          const r = await c.request<{ thread_id: string; title?: string | null }>(
            "thread/fork",
            { threadId: id },
          );
          newId = r.thread_id;
        } catch (e) {
          accepted = false;
          session.notice(
            (e as { code?: number })?.code === -32012
              ? tr("app.forkRunning")
              : tr("app.forkFailed", { error: formatError(e) }),
          );
          break;
        }
        // `thread/fork` 不发通知，侧栏行只能来自 listAll。先刷新再切，否则
        // 用户会短暂看到一个「列表里不存在」的会话。
        await sess.refreshThreads(targetSlot);
        // 预先写进**新会话**的草稿：输入框 value 直接读 view(id).draft，先写好
        // 才能在新会话首帧就显示。此刻 currentId 仍指向源会话，不能用 changeDraft。
        if (seed) store.setDraft(newId, seed);
        await selectThread(newId, { reveal: true });
        break;
      }
      case "clear":
        // 服务端 `thread/clear` 查 `state.threads`，只读冷态会报 unknown_thread；
        // 先轻量激活，失败就明确告知并保留界面。
        if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id))) {
          accepted = false;
          session.notice(tr("app.clearNotReady"));
          break;
        }
        try {
          await c.request("thread/clear", { threadId: id });
          session.reset();
          // 历史已清空：分页状态随之作废，否则顶部会残留「加载更早消息」按钮。
          store.resetPagination(id);
          // 清空是服务端权威的「历史没了」:本地内容缓存也必须跟着删,否则下次
          // 冷启预填会把刚清掉的内容画回来。
          deleteCachedContent(id);
          cachedAt.current.delete(id);
          session.notice(tr("app.cleared"));
        } catch (e) {
          accepted = false;
          // 失败绝不清界面:否则会出现"看着清了、服务端还记得"的假象。
          session.notice(tr("app.clearFailed", { error: formatError(e) }));
        }
        break;
      case "compact":
        // 压缩是长请求：受理即刻清稿、先插 running 卡再等回包、同一张卡原地演进。
        // 整条路径都在 `runCompact` 里（失败卡的重试也复用它）。这里**直接 return**，
        // 不落到共享末尾——那句「accepted 就按 submittedDraft 清稿」会在压缩结束后
        // 二次执行，把用户在压缩期间新敲的草稿一并清掉。
        return await runCompact(id, { submittedDraft });
      case "persistent": {
        // 长跑持久模式：只对当前（主）会话生效，不写全局默认、不跨会话继承。
        // 旁支里不可用（旁支只读、没有自己的权限/模式状态）；实验开关关着时给出
        // 明确提示，而不是当作未知命令或静默失败。
        if (isMobile && sideSessionRef.current.active !== null) {
          accepted = false;
          session.notice(tr("app.persistentInSide"));
          break;
        }
        if (persistentModeFlagEnabled !== true) {
          accepted = false;
          session.notice(tr("app.persistentFlagOff"));
          break;
        }
        const rawArg = (args ?? "").trim().toLowerCase();
        let want: boolean;
        if (rawArg === "") {
          // 无参 = 切换当前会话的持久模式。
          want = !view.persistentMode;
        } else if (rawArg === "on") {
          want = true;
        } else if (rawArg === "off") {
          want = false;
        } else {
          accepted = false;
          session.notice(tr("app.persistentInvalidArg"));
          break;
        }
        if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id))) {
          accepted = false;
          session.notice(tr("app.persistentNotReady"));
          break;
        }
        try {
          const r = await c.request<{ enabled?: boolean }>(
            "thread/setPersistentMode",
            { threadId: id, enabled: want },
          );
          // 服务端回包 `{ enabled }` 是权威值：立刻落进本地视图，避免在
          // `thread/persistentModeChanged` 推送到达前徽章/flags 仍是旧状态。
          const enabled = typeof r?.enabled === "boolean" ? r.enabled : want;
          store.mutateThread(id, (v) => {
            v.persistentMode = enabled;
            if (!enabled) v.sleeping = null;
          });
          session.notice(
            enabled ? tr("app.persistentEnabled") : tr("app.persistentDisabled"),
          );
        } catch (e) {
          accepted = false;
          session.notice(tr("app.persistentFailed", { error: formatError(e) }));
        }
        break;
      }
      default:
        accepted = false;
        // 与 `/help <unknown>` 同一张卡：错误行 + 完整目录。
        session.noticeBody({
          kind: "help",
          target: null,
          error: tr("app.unknownCommand", { name }),
        });
        break;
    }
    // Clearing by captured thread prevents a late command response (including
    // fork, which switches threads) from erasing another thread's draft.
    if (accepted && store.peek(id)?.draft === submittedDraft) store.setDraft(id, "");
    // 各分支都是就地往 `session` 上写 notice/card（可读性强、避免每处都包一层），
    // 收尾统一发一次通知：命令输出的上屏时机本来就是「命令执行完这一刻」。
    store.mutateSession(id, () => {});
    return accepted;
  };

  /** 发送闸门拒绝原因 → 用户可见提示文案。 */
  const sendGateMessage = (gate: SendGate): string => {
    switch (gate) {
      case "connecting":
        return tr("app.connectingWait");
      case "syncing":
        return tr("app.syncingWait");
      case "content_not_loaded":
        return tr("app.contentNotLoaded");
      case "attachment_blocked":
        return tr("app.sendBlockedAttachment");
    }
  };

  /**
   * 草稿态提交首条消息：确保 cwd、校验记忆配置、thread/start 成功后退出草稿，
   * 再沿发送链路把文本/链接/附件发给新会话；cwd 一旦确定就立刻乐观清空草稿输入
   * 与 __draft__ 附件（不等 listModels/newThread 往返），失败时再恢复。
   */
  const submitDraftThread = async (
    text: string,
    draftLinks?: DraftInlineLink[],
    attachmentsOverride?: PendingAttachment[],
  ): Promise<boolean> => {
    if (!draftThread) return false;
    const draftTargetSlot = draftSlot(draftThread);
    let c = clientRef.current;
    // 远端草稿：首条消息提交前必须先等连接完成，不能因为 client 还没建好就
    // 静默返回 false（用户看到的会是一条永远发不出去的消息）。建连失败给出
    // 明确错误，草稿文本/附件原样保留。
    if (draftTargetSlot !== LOCAL_SLOT && c === null && ensureSlotConnected) {
      await ensureSlotConnected(draftTargetSlot);
      c = clientRef.current;
    }
    if (!c) {
      if (draftTargetSlot !== LOCAL_SLOT) {
        setDraftError(tr("app.remoteDraftOffline"));
      }
      return false;
    }
    const connecting = !isRemoteClient() && status !== "connected";
    const gate = validateSendConnectionGate({
      offline,
      connecting,
      remote: isRemoteClient(),
      listSynced: listSyncedRef.current,
    });
    if (gate) {
      setDraftError(sendGateMessage(gate));
      return false;
    }
    const files = attachmentsOverride ?? pending[DRAFT_ATTACHMENT_KEY] ?? [];
    // 引用与附件一样是消息的一部分：草稿桶的引用同样随首条消息交接。
    const draftQuotes = pendingQuotes[DRAFT_ATTACHMENT_KEY] ?? [];
    if (!text.trim() && files.length === 0 && draftQuotes.length === 0) return false;
    setDraftError(null);
    const wantPersistent =
      draftThread.persistentMode === true && persistentModeFlagEnabled === true;
    let cwd = draftThread.cwd;
    if (cwd === null) {
      const picked = ensureDraftCwd ? await ensureDraftCwd(draftTargetSlot) : null;
      if (picked === null) return false; // 取消：留在草稿态，文本/附件原样保留
      cwd = picked;
    }
    // 乐观清稿：只清确实等于本次提交文本的草稿，旁路程序化发送不动用户正在
    // 编辑的其他文本；附件只在没有显式 override 时清 __draft__。
    const submittedLinks = draftLinks ?? draftThread.links;
    const optimisticClearDraftText = draftThread.text === text;
    const optimisticClearDraftFiles = attachmentsOverride === undefined && files.length > 0;
    const optimisticClearDraftQuotes = draftQuotes.length > 0;
    if (optimisticClearDraftText) {
      updateDraft?.((d) => ({ ...d, cwd, text: "", links: [] }));
    } else {
      updateDraft?.((d) => ({ ...d, cwd }));
    }
    if (optimisticClearDraftFiles) {
      setPending((prev) =>
        prev[DRAFT_ATTACHMENT_KEY]?.length ? { ...prev, [DRAFT_ATTACHMENT_KEY]: [] } : prev,
      );
    }
    if (optimisticClearDraftQuotes) {
      setPendingQuotes((prev) =>
        prev[DRAFT_ATTACHMENT_KEY]?.length
          ? { ...prev, [DRAFT_ATTACHMENT_KEY]: [] }
          : prev,
      );
    }
    // 规格 §2.3：记住的 modelRef 不在清单中 → 视为 null；remembered effort 不被
    // 当前模型支持 → 视为 null。清单读不到时保持原值，交给服务端降级。
    let modelRef = draftThread.modelRef;
    let reasoningEffort = draftThread.reasoningEffort;
    try {
      const catalog = await listModels((m, p) => c.request(m, p));
      ({ modelRef, reasoningEffort } = reconcileDraftModelAndEffort({
        catalog,
        modelRef,
        reasoningEffort,
      }));
    } catch {
      // 清单读取失败不阻断建会话。
    }
    const mode = draftThread.mode;
    updateDraft?.((d) => ({ ...d, cwd, modelRef, reasoningEffort }));
    persistNewThreadDefaults?.({ cwd, mode, modelRef, reasoningEffort });
    const newId = await newThread({
      cwd: cwd ?? undefined,
      permissionMode: mode,
      modelRef,
      reasoningEffort,
    });
    if (!newId) {
      // thread/start 失败：把乐观清掉的文本/链接/附件恢复到草稿（仅当用户在此
      // 期间没有重新输入内容时），保住「失败可重试」。
      if (optimisticClearDraftText) {
        updateDraft?.((d) =>
          d.text === "" && d.links.length === 0
            ? { ...d, cwd, modelRef, reasoningEffort, text, links: submittedLinks }
            : { ...d, cwd, modelRef, reasoningEffort },
        );
      }
      if (optimisticClearDraftFiles) {
        setPending((prev) =>
          (prev[DRAFT_ATTACHMENT_KEY]?.length ?? 0) === 0
            ? { ...prev, [DRAFT_ATTACHMENT_KEY]: files }
            : prev,
        );
      }
      if (optimisticClearDraftQuotes) {
        setPendingQuotes((prev) =>
          (prev[DRAFT_ATTACHMENT_KEY]?.length ?? 0) === 0
            ? { ...prev, [DRAFT_ATTACHMENT_KEY]: draftQuotes }
            : prev,
        );
      }
      return false;
    }
    clearDraft?.();
    if (wantPersistent) {
      try {
        const r = await c.request<{ enabled?: boolean }>("thread/setPersistentMode", {
          threadId: newId,
          enabled: true,
        });
        const enabled = typeof r?.enabled === "boolean" ? r.enabled : true;
        store.mutateThread(newId, (v) => {
          v.persistentMode = enabled;
          if (!enabled) v.sleeping = null;
        });
      } catch (e) {
        store.mutateSession(newId, (s) => {
          s.notice(tr("app.persistentFailed", { error: formatError(e) }));
        });
      }
    }
    // 不预写新会话的 pending/草稿：新会话输入框不该闪回已提交的文本与附件；
    // 若 turn/start 失败，由 sendInner 的 restoreDraftOnFailure 负责恢复。
    return sendInner(text, newId, submittedLinks, files, {
      restoreDraftOnFailure: true,
      quotesOverride: draftQuotes,
    });
  };

  /**
   * 冷态激活（spec §3.5）与上一轮激活失败的复述。返回 true 表示可以继续发送。
   *
   * 冷态首次发送先轻量激活运行环境（不重放历史），并**先清掉**上次失败留下的
   * `activationError`（再次点击发送会自动重试激活）。`ensureRuntimeActive` 同步
   * 登记 `pendingResumes`，随后的等待块因此能原样接管「等待提示 + 保留草稿 +
   * 切会话/改草稿取消 + 就绪自动续发」。
   */
  const startPendingActivation = (id: string): boolean => {
    if (isRemoteClient() && store.peek(id)?.runtimeState === "cold") {
      // 清 `activationError` 必须走会通知的写法：`ensureRuntimeActive` 可能在上
      // 面的快速路径里直接返回（会话已在跑），那时没人再补一次通知。
      const cold = store.peek(id);
      if (cold) store.setRuntimeState(id, cold.runtimeState, null);
      void ensureRuntimeActive(id);
    }
    const currentView = store.peek(id);
    const activationError = currentView?.activationError;
    if (activationError) {
      store.setSessionError(
        id,
        formatActivationError(tr, activationError, currentView?.activationErrorKind),
      );
      return false;
    }
    return true;
  };

  /**
   * 等待在途运行环境激活（含延迟提示与超时）。调用方已确认 `pendingResumes` 里
   * 有这条会话的激活 promise。返回 true 表示可以继续发送。
   */
  const awaitPendingActivation = async (c: RpcClient, id: string): Promise<boolean> => {
    const activating = pendingResumes.current.get(id);
    if (!activating) return true;
    const target = store.peek(id);
    const revision = selectionRevision.current;
    const submittedDraft = target?.draft;
    const preparing = tr("app.preparingSend");
    // 「这次等待还作数吗」的**唯一**判据。延迟提示与超时分支都要用它：窗口内
    // 换了会话/改了草稿/换了连接/进了旁支，就不该再弹等待条，也不该续发。
    const isStillWaiting = () =>
      clientRef.current === c &&
      selectionRevision.current === revision &&
      store.currentId === id &&
      store.peek(id) === target &&
      target?.draft === submittedDraft &&
      sideSessionRef.current.active === null;
    const outcome = await waitForPendingActivation({
      activation: activating.activation,
      isStillWaiting,
      hasPending: () => pendingResumes.current.has(id),
      onNotice: () => {
        if (!target) return false;
        store.setSessionError(id, preparing);
        return true;
      },
      onClearNotice: () => {
        if (target?.session.lastError === preparing) store.setSessionError(id, null);
      },
      setTimer: (fn, ms) => window.setTimeout(fn, ms),
      clearTimer: (h) => window.clearTimeout(h as number),
    });
    if (outcome.kind === "timeout") {
      // 超时前没来得及弹提示（窗口内就超时了）也要说一句，否则用户只看到
      // 什么都没发生；已经弹过提示的就换成「本次发送已取消」。
      if (
        store.peek(id) === target &&
        target &&
        (target.session.lastError === preparing ||
          (!outcome.noticeShown && isStillWaiting()))
      ) {
        store.setSessionError(id, tr("app.sendCancelledNotReady"));
      }
      return false;
    }
    if (outcome.kind === "rejected") {
      // 400ms 内唤醒就失败了：等待条还没来得及出现，若不在这里说原因，用户
      // 会以为点击发送毫无反应。草稿原样保留，重试走点击发送那条路。
      if (isStillWaiting() && target?.activationError) {
        store.setSessionError(
          id,
          formatActivationError(tr, target.activationError, target.activationErrorKind),
        );
      }
      return false;
    }
    return outcome.kind === "ready";
  };

  /**
   * 发送循环与方法自愈。`turn/start` ↔ `turn/interject` 最多翻转一次；带附件
   * 或引用绝不翻转（`turn/interject` 会静默丢掉附件）。`stale_context` 绝不自动
   * 重发：作废 epoch、清 warm/inFlight、回滚乐观回显并强制全量 resume。
   */
  const runSendAttempts = async (input: {
    c: RpcClient;
    id: string;
    /** 发包前捕获的目标槽位：成功后刷新列表只认它，不认当前活动槽位。 */
    targetSlot?: Slot;
    method: "turn/interject" | "turn/start";
    hasFiles: boolean;
    withAnchor: (
      m: "turn/interject" | "turn/start",
    ) => SendInputParams & {
      contextAnchor?: { contentEpoch: number; lastItemId: string | null };
    };
    rollbackOptimistic: () => void;
  }): Promise<boolean> => {
    const { c, id, targetSlot, hasFiles, withAnchor, rollbackOptimistic } = input;
    let method = input.method;
    let lastError: unknown = null;
    for (let hop = 0; hop < 2; hop += 1) {
      try {
        await c.request(method, withAnchor(method));
        // 用户介入：清掉这一对会话的跨端熔断计数（spec §6.4）。只在发成功时清，
        // 失败的回滚路径不算「用户已经接手」。
        onPeerRelayThreadReset?.(id);
        // 草稿、链接与待发附件已在发包前的同一次 `batch` 里乐观清空，这里不再
        // 重复写——重复写反而会误清用户在 RPC 飞行期间键入的新草稿。
        // 侧栏顺序的键是「用户最后一次输入」，服务端在 `prepare_turn_core` /
        // `turn/interject` 里就落了盘，此刻重拉即读到新顺序。
        void sess.refreshThreads(targetSlot);
        return true;
      } catch (e) {
        // 锚点已失效（会话在别处被清空）：绝不自动重发——用户的意图不该落到一个
        // 他没看过的上下文上。置 syncing、清掉两道会挡住重同步的守卫、走全量 resume
        // （spec §7.3）。先于既有的错误处理，否则会被当成普通失败。
        if (
          isRemoteClient() &&
          (e as { data?: { code?: string } } | undefined)?.data?.code ===
            "stale_context"
        ) {
          const v = store.peek(id);
          if (v) {
            // `0` 只是「强制作废」的哨兵：清掉 warm 后 selectThread 会走 resume 全量
            // 回放，回放中 upsertItems 会以真实世代覆盖它。
            store.mutateThread(id, (view) => {
              view.syncState = "syncing";
              view.session.adoptEpoch(0, null);
            });
          }
          warm.current.delete(id);
          inFlightResume.current.delete(id);
          store.setSessionError(id, tr("app.clearedElsewhere"));
          // 发送没有成功：乐观回声必须回滚，否则转录里会留下一条「已发出」的幽灵
          // 消息（与下方的普通失败路径一致）。草稿与待发附件保留，用户确认后可重发
          //（spec §7.3「草稿保留」）。
          rollbackOptimistic();
          void selectThread(id, { forceResume: true });
          return false;
        }
        lastError = e;
        const code = sendMethodMismatchCode(e);
        // 带附件时没有可换的方法：换到 turn/interject 只会丢掉附件。就地失败，
        // 把错误交给用户，附件留着重试。纯文本才做那一次方法互换。
        if (hasFiles || code === null) break;
        // Adopt the server's view so the next send (and the button) is right.
        method = method === "turn/interject" ? "turn/start" : "turn/interject";
        // 这两个写入必须通知订阅者：只靠 `setPending` 换引用让 App 重渲染，是
        // 恰好管用，但按 thread 订阅视图的地方（`useThreadVersion`）看不到这个
        // 翻转，按钮会停在旧状态。放进一次 `batch`，只通知一次。
        const adoptedActive = method === "turn/interject";
        store.batch(() => {
          store.mutateSession(id, (s) => {
            s.turnActive = adoptedActive;
          });
          store.setStatus(id, adoptedActive ? "running" : "idle");
        });
      }
    }
    store.setSessionError(id, formatError(lastError));
    // Roll back the optimistic bubble so a rejected send does not leave a
    // phantom user message. The draft, links and pending attachments are
    // restored too (only when still empty) so the user's text and files
    // survive a failed send for a retry.
    rollbackOptimistic();
    return false;
  };

  /**
   * 发一条用户消息。`threadIdOverride` 只给「刚建好会话、马上要往里发」的
   * 调用方用（一键安装 Superpowers）。
   *
   * 不加这个参数时行为与从前完全一致：读 `store.currentId`。之所以还要留这个
   * 口子，是因为 `newThread` 末尾的 `await sess.refreshThreads()` 是一个真实的
   * 异步窗口——用户在这期间切了会话，`store.currentId` 就不再是新建那一条，
   * 安装指令会落进别人家。把 id 显式带进来，比事后比对 state 更可靠。
   */
  const sendInner = async (
    text: string,
    threadIdOverride?: string,
    draftLinks?: DraftInlineLink[],
    attachmentsOverride?: PendingAttachment[],
    opts?: SendInternalOpts,
  ): Promise<boolean> => {
    // 草稿态提交首条消息：cwd、模型校正、thread/start 与失败恢复全在
    // submitDraftThread 里；成功后再沿本链路把文本/链接/附件发给新会话。
    // 放在 client 空值闸门前：远端草稿的 client 可能还没建好，要由
    // submitDraftThread 先 await ensureSlotConnected，不能在这里静默返回。
    if (threadIdOverride === undefined && draftThread !== null) {
      return submitDraftThread(text, draftLinks, attachmentsOverride);
    }

    const c = clientRef.current;
    if (!c) return false;
    // 发包前捕获槽位：RPC 飞行期间用户可能切走，刷新必须仍指向这条连接所在槽位。
    const targetSlot = activeSlotRef?.current;
    const connecting = !isRemoteClient() && status !== "connected";

    const id = threadIdOverride ?? store.currentId;
    if (!id) return false;
    // 离线时不发：缓存内容可以看，但不能对着它发消息（服务端根本收不到）。
    // 同样地，会话尚在对账中（syncing）也不能发：屏上可能还是旧缓存。
    // 已连上但列表还没对过账（spec §4.5）**只拦远端**：桌面端本地模式下没有
    // 这层不一致，保持原有行为。
    const connectionGate = validateSendConnectionGate({
      offline,
      connecting,
      remote: isRemoteClient(),
      listSynced: listSyncedRef.current,
    });
    if (connectionGate) {
      store.setSessionError(id, sendGateMessage(connectionGate));
      return false;
    }
    // 冷态激活 + 在途激活等待：任何早退都保留草稿、不自动重发。没有在途激活
    // 时不进入 async 等待，保持「点击即同步乐观清稿」的手感。
    if (!startPendingActivation(id)) return false;
    if (pendingResumes.current.has(id)) {
      if (!(await awaitPendingActivation(c, id))) return false;
    }

    // **失败态（failed）同样要拦**：它比 syncing 更危险——用户以为自己已经看到了
    // 完整上下文，其实一条都没到。
    const syncGate = validateSendContentGate({ syncState: store.peek(id)?.syncState });
    if (syncGate) {
      store.setSessionError(id, sendGateMessage(syncGate));
      return false;
    }
    // 这个会话待发送的附件/引用先取快照：成功要清空，失败要**留着**重试。
    const files = attachmentsOverride ?? pending[id] ?? [];
    const quotes = opts?.quotesOverride ?? pendingQuotes[id] ?? [];
    // 按类别分组：文档走清单 block，图片走内容 block，协议形态不同。
    const images = files.filter((f) => f.kind === "image");
    const documents = files.filter((f) => f.kind !== "image");
    // 附件/引用本身即消息：纯附件或纯引用（文本框为空）也允许发送。
    if (!text.trim() && files.length === 0 && quotes.length === 0) return false;

    const view = store.view(id);
    const session = view.session;
    const busyWithTurn =
      session.turnActive ||
      view.status === "running" ||
      view.status === "awaiting_approval";
    // 附件/引用与运行中冲突：`turn/interject` 会静默丢附件，直接拒绝。
    const attachmentGate = validateSendContentGate({
      hasAttachments: files.length > 0 || quotes.length > 0,
      busyWithTurn,
    });
    if (attachmentGate) {
      store.setSessionError(id, sendGateMessage(attachmentGate));
      return false;
    }
    // 行内链接：显式传入的优先，否则读该会话草稿里存着的 `draftLinks`（切到
    // 别的会话再发时也取的是目标会话自己的链接）。失效区间在这里被丢弃。
    const links = draftLinks ?? store.peek(id)?.draftLinks ?? [];
    const wireLinks = draftLinksToWire(text, links);
    // 乐观清稿/回滚守卫：只有当前会话草稿确实等于本次提交文本时才做清稿与
    // 失败恢复，避免外部程序化调用 `send("...")` 误清用户正在编辑的其他草稿。
    const optimistic = createOptimisticSendState({
      currentDraft: store.peek(id)?.draft,
      submittedText: text,
      attachmentsOverridden: attachmentsOverride !== undefined,
      fileCount: files.length,
      quoteCount: quotes.length,
      restoreDraftOnFailure: Boolean(opts?.restoreDraftOnFailure),
    });
    // 引用 block 与协议同形：不带 `textOffset`，`comment` 仅在有值时出现。
    const wireQuotes = pendingQuotesToWire(quotes);
    // 乐观回显只带**文档**：图片由服务端在回显的 item 上带 `images` 引用。
    // 回显写进 store 并立即通知：用户点发送的这一刻就看得到自己那条；与乐观
    // 清稿放进同一次 `batch`，订阅者只收到一次通知。
    store.batch(() => {
      store.mutateSession(id, (sess2) => {
        sess2.addUserMessage(
          text,
          documents.map((f) => ({ name: f.name, path: f.path, size: f.size })),
          wireLinks,
          wireQuotes,
        );
      });
      if (optimistic.optimisticClearDraft) {
        store.setDraftState(id, "", []);
      }
    });
    if (optimistic.optimisticClearPending) {
      setPending((prev) => (prev[id]?.length ? { ...prev, [id]: [] } : prev));
    }
    if (optimistic.optimisticClearQuotes) {
      setPendingQuotes((prev) => (prev[id]?.length ? { ...prev, [id]: [] } : prev));
    }
    // RPC 失败时把乐观回显与乐观清稿一起回滚；两项恢复都带守卫，绝不覆盖用户
    // 在等待期间新键入的文本/链接或新添加的附件。
    const rollbackOptimistic = () => {
      rollbackOptimisticSend({
        store,
        id,
        text,
        links,
        files,
        quotes,
        shouldRestoreDraft: optimistic.shouldRestoreDraft,
        shouldRestorePending: optimistic.shouldRestorePending,
        optimisticClearQuotes: optimistic.optimisticClearQuotes,
        setPending,
        setPendingQuotes,
      });
    };
    // 附件/图片 block 必须排在文本 block **之前**：服务端按顺序读，附件先入场。
    // 图片有 `uploadId` 时按句柄引用（远端），否则按本地路径（桌面端）。
    const params = buildSendInputParams({
      threadId: id,
      text,
      images,
      documents,
      wireQuotes,
      wireLinks,
    });
    // `turn/interject` 的入参只认文本——附件与引用会被服务端静默丢掉——所以带
    // 附件或引用时只能走 `turn/start`，纯文本才沿用方法自愈。
    const hasFiles = files.length > 0 || quotes.length > 0;
    const method = selectSendMethod({ hasFiles, busyWithTurn });
    // 上下文锚点（spec §7.1）：只在 `turn/start` 上发（`turn/interject` 是并入
    // 在途回合，不重开上下文），且仅手机端发；桌面端字节不变。`contentEpoch`
    // 未知（null）时不发——缺字段=保守，服务端就不校验。
    const withAnchor = (m: "turn/interject" | "turn/start") =>
      buildContextAnchor({
        remote: isRemoteClient(),
        contentEpoch: session.contentEpoch,
        lastServerItemId: session.lastServerItemId,
        method: m,
        params,
      });
    return runSendAttempts({
      c,
      id,
      targetSlot,
      method,
      hasFiles,
      withAnchor,
      rollbackOptimistic,
    });
  };

  /**
   * 公开的 `send`：保持 `ComposerActions["send"]` 的契约不变，内部选项不对外暴露。
   */
  const send = (
    text: string,
    threadIdOverride?: string,
    draftLinks?: DraftInlineLink[],
    attachmentsOverride?: PendingAttachment[],
  ): Promise<boolean> =>
    sendInner(text, threadIdOverride, draftLinks, attachmentsOverride);

  /**
   * 「一键安装 Superpowers」：起一个新会话，把安装指令发给 agent 去执行。
   *
   * 为什么不自己 `git clone`：安装要落到用户的磁盘上，必须走正常会话，让安装
   * 过程可见、按当前权限模式照常审批（spec 非目标第二条）。界面只负责把「去哪
   * 个目录、发什么指令」讲清楚。
   *
   * 顺序是有意的：先建会话、拿到 id，**然后**才记已读并关弹窗。反过来写的话，
   * 会话建失败时引导已经关掉了，用户既没装成也没有入口再点一次。
   */
  const installSuperpowers = async () => {
    // 优先用用户正在看的看板所属项目：安装是把 skill 放进 `~/.yi-agent/skills`
    // （与项目无关），但会话要有 cwd，落在看板项目里最符合用户当下的心智。
    const targetProject = kanbanProject ?? current?.info?.cwd ?? undefined;
    const threadId = await newThread(targetProject);
    if (!threadId) {
      // 抛给弹窗内联展示：弹窗不关，用户还能重试或改用手动命令。
      throw new Error(tr("app.installSessionFailed"));
    }
    markKanbanGuideSeen();
    setKanbanGuideOpen(false);
    // 显式带上 `threadId`：`newThread` 末尾还有一次 `refreshThreads()`，期间用户
    // 切了会话的话 `store.currentId` 已经不是这一条了。
    // 指令是要**发出去的消息内容**：按发送时的界面语言取，而不是模块加载时的。
    const sent = await send(superpowersInstallPrompt(), threadId);
    if (!sent) {
      store.setSessionError(threadId, tr("app.installSendFailed"));
    }
  };

  /** 向指定会话追加待发附件，按 `path` 去重以防重复卡片与重复发送。 */
  const enqueuePendingAttachments = (id: string, items: PendingAttachment[]): void => {
    if (items.length === 0) return;
    setPending((prev) => {
      const existing = prev[id] ?? [];
      const seen = new Set(existing.map((a) => a.path));
      const unique = items.filter((item) => {
        if (seen.has(item.path)) return false;
        seen.add(item.path);
        return true;
      });
      if (unique.length === 0) return prev;
      return { ...prev, [id]: [...existing, ...unique] };
    });
  };

  /** 向当前会话（或草稿态专用键）追加待发附件（拖拽分流与选择器共用去重语义）。 */
  const addPendingAttachments = (items: PendingAttachment[]): void => {
    const id = attachmentTarget();
    if (!id) return;
    enqueuePendingAttachments(id, items);
  };

  /**
   * 附件入口（桌面端）：一次「原生多选 → 逐个预检 → 入待发列表」。
   *
   * 文档与图片**共用一个选择器**：`filters` 给出并集（默认项）与两个收窄项，用户不必
   * 先判断文件属于哪一类；分类由路径扩展名决定（两个白名单互斥，见
   * `pendingKindFromPath`），再按类选各自的预检函数（上限不同：文档 50 MB、图片
   * 20 MB）。发送时的协议形态仍由 `kind` 决定，本入口只负责带对 `kind` 入列。
   *
   * 逐个本地预检：不合格的就地报错（写进会话错误）并丢弃，合格的才进待发列表。
   * 报错与加入互不影响——一次多选里混着好坏文件是常态，不能因为一个坏文件把
   * 整次选择作废。
   */
  const pickIntoSession = async (): Promise<void> => {
    const id = attachmentTarget();
    if (!id) return;
    // iOS/远端没有原生选择器：桌面端能力，在别处不假装有。远端图片走自己的路
    // （见 `pickImagesOnRemote`），同样不碰这里。
    if (!isTauriRuntime() || isRemoteClient()) return;
    const { open } = await import("@tauri-apps/plugin-dialog");
    const picked = await open({
      directory: false,
      multiple: true,
      filters: [
        // 默认项是并集：一次选择里文档与图片都能选。
        {
          name: tr("app.filter.all"),
          extensions: [...ATTACHMENT_EXTENSIONS, ...IMAGE_EXTENSIONS],
        },
        { name: tr("app.filter.documents"), extensions: [...ATTACHMENT_EXTENSIONS] },
        { name: tr("app.filter.images"), extensions: [...IMAGE_EXTENSIONS] },
      ],
    });
    // 多选回数组；单选/取消回字符串或 null。统一成数组再处理。
    const paths = Array.isArray(picked) ? picked : picked ? [picked] : [];
    if (paths.length === 0) return;

    const problems: string[] = [];
    const accepted: PendingAttachment[] = [];
    for (const p of paths) {
      const name = fileNameOf(p);
      // 桌面端拿不到 file size（dialog 只给路径）：大小交给服务端权威校验，
      // 这里只做扩展名预检——传 size=0 意为"未知"，不会误判为超限，避免把
      // 注定被拒的类型发出去。
      //
      // 分类先于预检：扩展名决定走哪套白名单/上限。文档与图片的白名单互斥，
      // 故一个路径只会落到其中一支。
      const kind = pendingKindFromPath(p);
      const problem =
        kind === "image"
          ? imageAttachmentProblem(p, 0)
          : attachmentProblem(p, 0);
      if (problem) {
        problems.push(tr("app.attachmentProblem", { name, problem }));
        continue;
      }
      accepted.push({ path: p, name, size: 0, kind });
    }
    enqueuePendingAttachments(id, accepted);
    if (problems.length > 0) {
      reportError(id, problems.join("；"));
    }
  };

  /**
   * 附件入口：桌面端打开一次原生多选（文档与图片混选，按扩展名分流）；远端
   * （iOS）没有共享文件系统，回落为图片专用选择器（那里本就不支持文档附件）。
   */
  const pickAttachments = (): Promise<void> =>
    !isTauriRuntime() || isRemoteClient() ? pickImagesOnRemote() : pickIntoSession();

  /**
   * 远端（iOS）的图片选择器：webview 自带的 `<input type="file">`。
   *
   * 这里没有 Tauri dialog（那是桌面端能力），也不该有：iOS 上相册由系统选择器
   * 交付，`accept="image/*"` 让系统只显示图片，`multiple` 允许多选。选中的是
   * `File`（字节在本地内存里，iOS 与桌面不共享文件系统），故必须分片上传。
   *
   * 选择器是**当场造、用完即摘**的：没有任何 UI 依赖它长期存在，挂一个隐藏 input
   * 在 DOM 里只会多一份要维护的状态。
   *
   * 与 `pickIntoSession` 同一套「逐个处理、好坏互不影响」的语义：坏的（预检不过、
   * 或上传失败）就地报错并丢弃，好的照常入列；一次多选里混着好坏是常态，不能因为
   * 一个坏文件把整次选择作废。
   */
  const pickImagesOnRemote = async (): Promise<void> => {
    // 草稿态没有 threadId：`uploadImage` 必须落在一个真实会话的工作区里，不能
    // 拿 `__draft__` 冒充 id 上传到错误位置。明确提示、拒绝上传，等会话创建后再选。
    if (draftThread !== null) {
      setDraftError(tr("home.draftRemoteImageUnsupported"));
      return;
    }
    const id = store.currentId;
    if (!id) return;
    // 注意：`pickImageFiles()` 必须在**用户手势的同一个任务**里被调用（它内部
    // `input.click()` 才会打开系统选择器）。所以它之前不许插入任何 `await`——加了
    // 一个就会让 iOS 静默地什么都不弹。
    const files = await pickImageFiles();
    if (files.length === 0) return;
    // 预热与随后的分片上传并行：用户还在等上传时，运行环境已经在建了。
    // 放在这里而不是 `pickImageFiles()` 之前——那会插入一次多余调用，干扰 iOS
    // 系统选择器必须在用户手势同一任务里被打开这条约束（见上）。
    maybePrewarmRuntime(id);

    const problems: string[] = [];
    const accepted: PendingAttachment[] = [];
    for (const file of files) {
      // 预检用本地就能知道的字节数与文件名：不合格的不必先花带宽传上去再被拒。
      //
      // HEIC/HEIF 是唯一例外——`IMAGE_EXTENSIONS` 白名单里没有它，但那条路**正是**
      // 要给 `uploadImage` 去转码的（iOS 相册默认就是 HEIC，在这里拦下等于这个功能
      // 永远走不到）。所以对 HEIC 只保留 20 MB 上限，扩展名白名单交给转码那一步：
      // 转不动就由 `uploadImage` 抛明确的 HEIC 错误。非 HEIC 仍走完整预检。
      const problem = isHeic(file)
        ? imageSizeProblem(file.size)
        : imageAttachmentProblem(file.name, file.size);
      if (problem) {
        problems.push(`${file.name}：${problem}`);
        continue;
      }
      try {
        // 上传成功即以服务端返回的**工作区相对路径**入列：`image/read` 以会话 cwd
        // 为根，只有这个路径能读回缩略图（OS 对话框给的绝对路径做不到）。
        const { uploadId, path } = await uploadImage(rpcCall, id, file);
        accepted.push({
          path,
          name: file.name,
          size: file.size,
          kind: "image",
          uploadId,
        });
      } catch (e) {
        problems.push(
          tr("app.attachmentReadError", { name: file.name, error: formatError(e) }),
        );
      }
    }
    if (accepted.length > 0) {
      setPending((prev) => ({
        ...prev,
        [id]: [...(prev[id] ?? []), ...accepted],
      }));
    }
    if (problems.length > 0) {
      store.setSessionError(id, problems.join("；"));
    }
  };

  /** 从当前会话（或草稿态专用键）的待发列表里移除一个附件（用户点了 chip 上的叉）。 */
  const removePendingAttachment = (path: string): void => {
    const id = attachmentTarget();
    if (!id) return;
    setPending((prev) => ({
      ...prev,
      [id]: (prev[id] ?? []).filter((a) => a.path !== path),
    }));
  };

  const [stoppingByThread, setStoppingByThread] = useState<Record<string, boolean>>({});
  const clearStopping = useCallback((id: string) => {
    setStoppingByThread((prev) => {
      if (!prev[id]) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
  }, []);
  // `turnActive` 由服务端状态驱动（turn/completed 或 thread/status/updated）。
  // 它一变为 false，说明这一轮已经停下（或本地被纠正），stopping 过渡态就该结束。
  useEffect(() => {
    if (store.currentId && current?.session.turnActive === false) {
      clearStopping(store.currentId);
    }
  }, [store.currentId, current?.session.turnActive, clearStopping]);

  const interrupt = () => {
    const id = store.currentId;
    if (!id) return;
    if (stoppingByThread[id]) return;
    const client = clientRef.current;
    if (!client) {
      store.setSessionError(id, tr("input.stopUnavailable"));
      return;
    }
    setStoppingByThread((prev) => ({ ...prev, [id]: true }));
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        reject(new Error(tr("input.stopTimeout")));
      }, STOP_REQUEST_TIMEOUT_MS);
    });
    Promise.race([
      client.request<{ alreadyIdle?: boolean }>("turn/interrupt", { threadId: id }),
      timeout,
    ])
      .then((resp) => {
        // 服务端说「本来就没在跑」：本地那枚 Stop 是过期状态（`turn/completed`
        // 在出站队列被灌满时丢了）。立刻纠正，否则按钮会一直显示 Stop，用户
        // 以为没点到，反复点也只是空转。不清 items——历史内容本身没有错。
        if (resp?.alreadyIdle) {
          store.mutateSession(id, (sess2) => {
            sess2.clearTurn();
          });
          clearStopping(id);
        }
        // 正常受理（alreadyIdle: false）时保持 stopping，等 turnActive 变 false
        // 或 turn/completed 清掉它。
      })
      .catch((e) => {
        store.setSessionError(id, formatError(e));
        clearStopping(id);
      })
      .finally(() => {
        if (timer !== undefined) clearTimeout(timer);
      });
  };

  return {
    send,
    onSlashCommand,
    runCompact,
    handleRetryCompact,
    pickIntoSession,
    pickImagesOnRemote,
    pickAttachments,
    removePendingAttachment,
    addPendingAttachments,
    installSuperpowers,
    stopTurn: interrupt,
    stopping: Boolean(store.currentId && stoppingByThread[store.currentId]),
  };
}
