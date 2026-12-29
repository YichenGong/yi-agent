/**
 * `useComposerActions.ts::sendInner` 与草稿提交路径的纯辅助函数。
 *
 * 这里只放可单测的纯决策 / 无 React 依赖的收尾逻辑：校验闸门、wire 参数构造、
 * 发送方法选择、上下文锚点、乐观清稿/回滚与等待运行环境激活的定时器编排。
 * 真实副作用（`newThread`、`turn/start` / `turn/interject`、`ensureRuntimeActive`、
 * `selectThread`）仍留在 `useComposerActions.ts`。
 */
import type { PendingAttachment } from "./attachmentLimits";
import type { InlineLink } from "./generated/InlineLink";
import type { DraftInlineLink } from "./inlineLinks";
import type { ModelList } from "./models";
import { entrySupportedEfforts } from "./modelPicker";
import type { TextQuote } from "./protocol";
import type { PendingQuote } from "./textQuoteAnchor";
import { SYNC_IDLE_TIMEOUT_MS } from "./syncWatchdog";
import type { ThreadStore } from "./threadStore";

/** 等待运行环境激活时，延迟多久才把「正在准备运行环境」的长提示摆出来。 */
export const PREPARING_NOTICE_DELAY_MS = 400;

/** 激活等待兜底超时（与历史看门狗同一阈值）。 */
export const PREPARING_WAIT_TIMEOUT_MS = SYNC_IDLE_TIMEOUT_MS;

/**
 * 草稿提交前的模型/推理强度校正（规格 §2.3）。
 *
 * 记住的 modelRef 不在清单中 → 视为 null；remembered effort 不被当前模型支持
 * → 视为 null。清单读不到（`null`）时保持原值，交给服务端降级。
 */
export function reconcileDraftModelAndEffort(input: {
  catalog: ModelList | null;
  modelRef: string | null;
  reasoningEffort: string | null;
}): { modelRef: string | null; reasoningEffort: string | null } {
  let { modelRef, reasoningEffort } = input;
  const { catalog } = input;
  if (catalog === null) return { modelRef, reasoningEffort };
  if (modelRef !== null && !catalog.models.some((m) => m.name === modelRef)) {
    modelRef = null;
  }
  if (reasoningEffort !== null) {
    const supported = entrySupportedEfforts(catalog, modelRef);
    if (supported !== null && !supported.includes(reasoningEffort)) {
      reasoningEffort = null;
    }
  }
  return { modelRef, reasoningEffort };
}

/** 发送闸门的拒绝原因。 */
export type SendGate =
  | "connecting"
  | "syncing"
  | "content_not_loaded"
  | "attachment_blocked";

/**
 * 连接期闸门：离线 / 连接中 / 远端列表尚未对账。
 *
 * `sendInner` 在拿到会话 id 后先过这道门，再过运行环境激活（冷态发送要等激活）。
 */
export function validateSendConnectionGate(input: {
  offline: boolean;
  connecting: boolean;
  remote: boolean;
  listSynced: boolean;
}): SendGate | null {
  if (input.offline || input.connecting) return "connecting";
  if (input.remote && !input.listSynced) return "syncing";
  return null;
}

/**
 * 内容期闸门：内容同步失败/中，以及带附件时拒绝并入在跑回合
 * （`turn/interject` 会静默丢掉附件）。
 */
export function validateSendContentGate(input: {
  syncState?: string | null;
  hasAttachments?: boolean;
  busyWithTurn?: boolean;
}): SendGate | null {
  if (input.syncState === "failed") return "content_not_loaded";
  if (input.syncState === "syncing") return "syncing";
  if (input.hasAttachments && input.busyWithTurn) return "attachment_blocked";
  return null;
}

/** 全量发送闸门（连接期 + 内容期；两段都未给值时对应判据不生效）。 */
export function validateSendGates(input: {
  offline: boolean;
  connecting: boolean;
  remote: boolean;
  listSynced: boolean;
  syncState?: string | null;
  hasAttachments?: boolean;
  busyWithTurn?: boolean;
}): SendGate | null {
  return (
    validateSendConnectionGate(input) ?? validateSendContentGate(input)
  );
}

/** 待发引用 → wire `TextQuote`（`comment` 为空串时省略，`textOffset` 不上线）。 */
export function pendingQuotesToWire(quotes: PendingQuote[]): TextQuote[] {
  return quotes.map((q) => {
    const comment =
      typeof q.comment === "string" && q.comment.trim() !== ""
        ? q.comment
        : undefined;
    return {
      id: q.id,
      itemId: q.itemId,
      text: q.text,
      ...(comment !== undefined ? { comment } : {}),
      ...(q.prefix !== undefined ? { prefix: q.prefix } : {}),
      ...(q.suffix !== undefined ? { suffix: q.suffix } : {}),
    };
  });
}

/** `turn/start` / `turn/interject` 的 input block。 */
export type SendInputBlock =
  | { type: "uploaded_image"; uploadId: string }
  | { type: "image"; path: string }
  | { type: "attachment"; path: string }
  | ({ type: "quote" } & TextQuote)
  | { type: "text"; text: string; links?: InlineLink[] };

/** `turn/start` / `turn/interject` 的参数形状。 */
export interface SendInputParams {
  threadId: string;
  input: SendInputBlock[];
}

/**
 * 构造 `turn/start` / `turn/interject` 的 wire 参数。
 *
 * 附件/图片 block 必须排在文本 block **之前**：服务端按顺序读，附件先入场。
 * 图片有 `uploadId` 时按句柄引用（远端），否则按本地路径。纯附件（文本为空）时
 * 仍保留一个空文本 block 以维持既有基线形状。
 */
export function buildSendInputParams(input: {
  threadId: string;
  text: string;
  images: PendingAttachment[];
  documents: PendingAttachment[];
  wireQuotes: TextQuote[];
  wireLinks: InlineLink[];
}): SendInputParams {
  const { threadId, text, images, documents, wireQuotes, wireLinks } = input;
  return {
    threadId,
    input: [
      ...images.map((f) =>
        f.uploadId
          ? { type: "uploaded_image" as const, uploadId: f.uploadId }
          : { type: "image" as const, path: f.path },
      ),
      ...documents.map((f) => ({
        type: "attachment" as const,
        path: f.path,
      })),
      ...wireQuotes.map((q) => ({
        type: "quote" as const,
        id: q.id,
        itemId: q.itemId,
        text: q.text,
        ...(q.comment !== undefined ? { comment: q.comment } : {}),
        ...(q.prefix !== undefined ? { prefix: q.prefix } : {}),
        ...(q.suffix !== undefined ? { suffix: q.suffix } : {}),
      })),
      // 没有链接时保持 dst 基线形状 `{ type: "text", text }`（不凭空多一个空数组）。
      wireLinks.length > 0
        ? { type: "text" as const, text, links: wireLinks }
        : { type: "text" as const, text },
    ],
  };
}

/**
 * 选择发送方法：带附件或引用时只能走 `turn/start`（`turn/interject` 会丢附件），
 * 纯文本且会话正忙时沿用 `turn/interject`。
 */
export function selectSendMethod(input: {
  hasFiles: boolean;
  busyWithTurn: boolean;
}): "turn/interject" | "turn/start" {
  return !input.hasFiles && input.busyWithTurn ? "turn/interject" : "turn/start";
}

/**
 * 上下文锚点（spec §7.1）：客户端声明它以为的会话世代与游标。
 *
 * 只在 `turn/start` 上发（`turn/interject` 是并入在途回合，不重开上下文），且
 * 仅手机端发；桌面端字节不变。`contentEpoch` 未知（null）时不发——缺字段=保守。
 */
export function buildContextAnchor<T extends SendInputParams>(input: {
  remote: boolean;
  contentEpoch: number | null;
  lastServerItemId: string | null;
  method: "turn/interject" | "turn/start";
  params: T;
}): T & { contextAnchor?: { contentEpoch: number; lastItemId: string | null } } {
  const { remote, contentEpoch, lastServerItemId, method, params } = input;
  return remote && contentEpoch !== null && method === "turn/start"
    ? {
        ...params,
        contextAnchor: {
          contentEpoch,
          lastItemId: lastServerItemId,
        },
      }
    : params;
}

/** 乐观清稿/回滚的守卫标志。 */
export interface OptimisticSendState {
  /** 当前会话草稿确实等于本次提交文本：才做清稿与失败恢复。 */
  optimisticClearDraft: boolean;
  /** 失败时是否恢复草稿（乐观清稿或显式 `restoreDraftOnFailure`）。 */
  shouldRestoreDraft: boolean;
  /** 只有待发列表（不是显式 override）才在乐观阶段清空。 */
  optimisticClearPending: boolean;
  /** 失败时是否恢复待发附件。 */
  shouldRestorePending: boolean;
  /** 引用附件非空：发送时乐观清空、失败回滚。 */
  optimisticClearQuotes: boolean;
}

/** 由当前草稿/待发状态推出乐观清稿与失败回滚的守卫标志。 */
export function createOptimisticSendState(input: {
  currentDraft: string | null | undefined;
  submittedText: string;
  attachmentsOverridden: boolean;
  fileCount: number;
  quoteCount: number;
  restoreDraftOnFailure: boolean;
}): OptimisticSendState {
  const optimisticClearDraft = input.currentDraft === input.submittedText;
  const optimisticClearPending = !input.attachmentsOverridden && input.fileCount > 0;
  return {
    optimisticClearDraft,
    shouldRestoreDraft: optimisticClearDraft || input.restoreDraftOnFailure,
    optimisticClearPending,
    shouldRestorePending:
      optimisticClearPending || (input.restoreDraftOnFailure && input.fileCount > 0),
    optimisticClearQuotes: input.quoteCount > 0,
  };
}

/** `rollbackOptimisticSend` 的依赖（真实 store + 两个 state setter）。 */
export interface RollbackOptimisticInput {
  store: Pick<ThreadStore, "batch" | "mutateSession" | "peek" | "setDraftState">;
  id: string;
  text: string;
  links: DraftInlineLink[];
  files: PendingAttachment[];
  quotes: PendingQuote[];
  shouldRestoreDraft: boolean;
  shouldRestorePending: boolean;
  optimisticClearQuotes: boolean;
  setPending: (
    update: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>,
  ) => void;
  setPendingQuotes: (
    update: (prev: Record<string, PendingQuote[]>) => Record<string, PendingQuote[]>,
  ) => void;
}

/**
 * RPC 失败时把乐观回显与乐观清稿一起回滚。
 *
 * 两项恢复都带空值守卫，绝不覆盖用户在等待期间新键入的文本/链接或新添加的
 * 附件/引用。
 */
export function rollbackOptimisticSend(input: RollbackOptimisticInput): void {
  const { store, id, text, links, files, quotes } = input;
  store.batch(() => {
    store.mutateSession(id, (sess) => {
      sess.dropLocalUserMessage(text);
    });
    if (input.shouldRestoreDraft) {
      const cur = store.peek(id);
      if (cur && cur.draft === "" && cur.draftLinks.length === 0) {
        store.setDraftState(id, text, links);
      }
    }
  });
  if (input.shouldRestorePending) {
    input.setPending((prev) =>
      (prev[id]?.length ?? 0) === 0 ? { ...prev, [id]: files } : prev,
    );
  }
  if (input.optimisticClearQuotes) {
    input.setPendingQuotes((prev) =>
      (prev[id]?.length ?? 0) === 0 ? { ...prev, [id]: quotes } : prev,
    );
  }
}

/** 定时器句柄：不绑定 DOM `number` 或 Node `Timeout` 的具体类型。 */
export type TimerHandle = unknown;

/** 等待运行环境激活的结果。 */
export type PendingActivationOutcome =
  | { kind: "ready" }
  | { kind: "rejected" }
  | { kind: "timeout"; noticeShown: boolean }
  | { kind: "abandoned" };

/**
 * 等待一次在途运行环境激活（含延迟提示与超时）。
 *
 * 不立刻写提示：绝大多数唤醒在 100ms 量级，同步上屏再清掉只会闪一下；只有拖过
 * `noticeDelayMs` 仍在等，才调用 `onNotice` 把长提示摆出来（返回 `true` 才算
 * 真的摆上了）。两边定时器都清理：激活先到就别再弹等待条，超时先到就别再留
 * 一个空转的等待定时器。
 */
export async function waitForPendingActivation(input: {
  activation: Promise<boolean>;
  isStillWaiting: () => boolean;
  hasPending: () => boolean;
  onNotice: () => boolean;
  onClearNotice: () => void;
  noticeDelayMs?: number;
  timeoutMs?: number;
  setTimer?: (fn: () => void, ms: number) => TimerHandle;
  clearTimer?: (handle: TimerHandle) => void;
}): Promise<PendingActivationOutcome> {
  const noticeDelayMs = input.noticeDelayMs ?? PREPARING_NOTICE_DELAY_MS;
  const timeoutMs = input.timeoutMs ?? PREPARING_WAIT_TIMEOUT_MS;
  const setTimer: (fn: () => void, ms: number) => TimerHandle =
    input.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer: (h: TimerHandle) => void =
    input.clearTimer ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));

  let noticeShown = false;
  const noticeTimer = setTimer(() => {
    if (!input.isStillWaiting() || !input.hasPending()) return;
    noticeShown = input.onNotice();
  }, noticeDelayMs);

  let waitTimer: TimerHandle | undefined;
  let activated: boolean | "timeout";
  try {
    activated = await Promise.race([
      input.activation,
      new Promise<"timeout">((resolve) => {
        waitTimer = setTimer(() => resolve("timeout"), timeoutMs);
      }),
    ]);
  } finally {
    clearTimer(noticeTimer);
    if (waitTimer !== undefined) clearTimer(waitTimer);
  }

  if (activated === "timeout") return { kind: "timeout", noticeShown };
  if (noticeShown) input.onClearNotice();
  if (!activated) return { kind: "rejected" };
  if (!input.isStillWaiting() || input.hasPending()) return { kind: "abandoned" };
  return { kind: "ready" };
}
