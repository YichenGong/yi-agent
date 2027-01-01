import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ReactNode, RefObject } from "react";
import type { Item, RetryCause, TextQuote } from "../lib/protocol";
import {
  captureSelectionQuote,
  computeRelativeRects,
  resolveQuoteRange,
  type PendingQuote,
  type PendingSideQuote,
  type RelativeRect,
} from "../lib/textQuoteAnchor";
import { SelectionPopover } from "./SelectionPopover";
import { QuoteCommentPopover } from "./QuoteCommentPopover";
import { ScrollToBottomButton, shouldShowScrollToBottom } from "./ScrollToBottomButton";
import { UserMessageQuotes } from "./UserMessageQuotes";
import { fileNameOf } from "../lib/attachmentLimits";
import type { NoticeItem, ReasoningItem } from "../lib/session";
import {
  groupTranscriptByTurn,
  projectVisibleTranscript,
  type TranscriptBlock,
  type TurnTiming,
  type VisibleTranscriptProjection,
} from "../lib/turnProcessGroup";
import { useImageData, type ImageReadCall } from "../lib/useImageData";
import { useTranscriptScroll } from "../hooks/useTranscriptScroll";
import { measureTranscript, type WindowMeasurement } from "../lib/transcriptGeometry";
import { findAnchor, type ItemBox, type ViewAnchor } from "../lib/viewAnchor";
import { useThrottledText } from "../lib/useThrottledText";
import { itemText } from "../lib/itemText";
import { createHeightBook } from "../lib/heightBook";
import { useTranscriptWindow } from "../hooks/useTranscriptWindow";
import { DEFAULT_LIMITS } from "../lib/transcriptWindow";
import type { TranscriptWindowApi } from "../hooks/useTranscriptWindow";
import { AgentMessage } from "./MarkdownText";
import { ConfigCard } from "./ConfigCard";
import { ContextCard } from "./ContextCard";
import { HelpCard } from "./HelpCard";
import { UsageCard } from "./UsageCard";
import { CompactCard } from "./CompactCard";
import { ToolCallCard } from "./ToolCallCard";
import { UserMessageText } from "./UserMessageText";
import { IncomingSessionBubble } from "./IncomingSessionBubble";
import { parseIncomingSessionMessage } from "../lib/incomingSessionMessage";
import { SEARCH_HIT_SELECTOR } from "../hooks/useTranscriptSearch";
import { HighlightText } from "./HighlightText";
import { computeMarkRestoreOffset, resolveActiveSearchMark } from "../lib/searchViewport";
import { TranscriptPlaceholder } from "./TranscriptPlaceholder";
import { useI18n } from "../lib/i18n";
import { ReasoningBlock } from "./ReasoningBlock";
import { TurnProcessFold, type TurnProcessToggleSource } from "./TurnProcessFold";

/**
 * 一张图片引用（path → 分片读取 → 对象 URL）。`refs` 由服务端下发、长度固定，
 * 依赖下标是安全的。
 */
function BubbleImage({
  path,
  threadId,
  call,
}: {
  path: string;
  threadId: string | null;
  call: ImageReadCall;
}) {
  const { t } = useI18n();
  const { url, error } = useImageData(path, { threadId, call });
  if (error) {
    return (
      <div className="rounded border border-red-400/40 bg-red-500/10 px-2 py-1 text-xs text-red-200">
        {t("chat.imageLoadFailed", { error })}
      </div>
    );
  }
  if (!url) return null;
  return (
    <img
      src={url}
      alt="attached"
      data-testid="bubble-image"
      className="max-h-64 max-w-full rounded"
    />
  );
}

/**
 * `ToolCallCard` memoized on its `item` (and the stable `threadId`/`call`).
 *
 * `Session.apply` replaces the slot with a *new* item object when a tool call
 * starts or completes, so identity is a sound signal here: the same object means
 * the card cannot have changed. Without this boundary every streamed text delta
 * re-rendered every settled tool card (re-serializing its JSON with
 * `JSON.stringify(item.input, null, 2)`), which is unbounded work that grows with
 * the transcript and competes with the sidebar spinner for the main thread.
 *
 * The two image props are deliberately stable — `threadId` is a primitive and
 * `call` is the host's `useCallback([])` seam — so passing them does not weaken
 * the memo. (Do not inline an arrow/object here; that would defeat it.)
 */
const ToolCallRow = memo(ToolCallCard);

/**
 * 未注入 `call` 时的替身（测试/嵌入场景）。**必须是模块级常量**：若在这里写内联
 * 箭头，`ChatItem` 每次渲染都会换新引用，`ToolCallRow` 的 memo 就永远不命中。
 */
const NO_CALL: ImageReadCall = () => Promise.reject(new Error("image/read unavailable"));

/**
 * 当前搜索命中落在一个思考块上时，把它转成 `ChatItem.searchRevealKey` 的载荷。
 * `key` 里带命中 offset：同一条思考块内切换到另一个命中时也要重新展开一次。
 */
type ActiveReasoningReveal = { itemId: string; key: string } | null;

/**
 * One transcript item.
 *
 * `text` is passed as its own primitive prop on purpose. `item/delta` mutates
 * the trailing agent message **in place**, so `prev.item === next.item` always
 * holds; a comparator that read `item.text` would be comparing the current
 * value against itself and the streamed reply would freeze. Comparing the
 * `text` prop instead lets the comparator notice the change while leaving every
 * other message untouched.
 *
 * The tail is handed `itemText(tail)` for every item type, not just an agent
 * message: `thread/reasoningDelta` also appends in place, so a CoT block that
 * is still growing at the tail needs the same treatment (`item.text` alone
 * would compare against itself and the block would stop updating). A settled
 * prefix item never sees a changing `text`, so this costs it nothing.
 *
 * The item-owned branches (notice / user bubble / tool call) read `item`
 * directly: those are replaced object-first, never mutated in place.
 *
 * `threadId` / `call` are the image-read seam (see `App`'s `imageCall`); both are
 * stable, so they do not affect that memoization.
 */
const ChatItem = memo(
  function ChatItem({
    item,
    text,
    threadId,
    call,
    onLoadFullItem,
    onOpenThread,
    environmentLabelOf,
    query,
    index = -1,
    region = "history",
    onRetryCompact,
    compactRetryDisabled = false,
    streaming = false,
    searchRevealKey = null,
    onQuoteSelect,
  }: {
    item: Item | NoticeItem | ReasoningItem;
    text: string;
    threadId: string | null;
    call: ImageReadCall;
    /** 点击用户消息里的引用卡片：宿主据此定位并短暂高亮原文。 */
    onQuoteSelect?: (quote: TextQuote) => void;
    /** 展开被截断的 toolCall 时取全文；无会话/桌面端为 `undefined`。 */
    onLoadFullItem?: (itemId: string) => Promise<void>;
    /** 点击跨会话来信气泡的来源徽标时跳转到对应会话。 */
    onOpenThread?: (threadId: string, environment?: string) => void;
    environmentLabelOf?: (env: string) => string;
    /** 搜索关键词。空串表示未在搜索，不产生任何 mark。 */
    query: string;
    /**
     * 该条在 `items` 里的**绝对** index。测量层直接读 `data-item-index`，
     * 不再让 hook 用 `window.start + 相对序号` 换算（tail 不在历史窗口内，
     * 那样换算会把历史边界比错）。
     */
    index?: number;
    /** 历史区还是恒挂的 live tail。历史 gap 只由 `history` 行计算。 */
    region?: "history" | "tail";
    /**
     * `/compact` 失败卡上的「重试」入口。参数是那张卡自己的 notice id，宿主据此
     * 原地把同一张卡切回 `running`，而不是再插一张新卡。
     */
    onRetryCompact?: (noticeId: string) => void;
    /** 本会话正在压缩或正跑一轮时禁用重试，避免与进行中的工作冲突。 */
    compactRetryDisabled?: boolean;
    /**
     * 该思考块是否仍在流式接收 delta。只对 `LiveTail` 里 `id === activeReasoningId`
     * 的那一条为 `true`；历史块与已结束的块恒为 `false`，因此不产生任何动画。
     */
    streaming?: boolean;
    /**
     * 该思考块被「当前搜索命中」指向时，透传给 `ReasoningBlock` 的展开键；
     * 其余情况为 `null`。`ReasoningBlock` 据此同步展开并滚动到命中。
     */
    searchRevealKey?: string | null;
  }) {
    // 阅读锚点必须挂在实际生成布局盒的节点上：`display: contents` 的矩形恒为
    // 零，采集会把所有消息视为同一位置并错误选中最后一条。用纵向 flex 容器
    // 保留子消息 self-start/self-end 的对齐，禁止收缩以保持可滚动的自然高度。
    const node = (() => {
      switch (item.type) {
        case "notice": {
          // 卡片型 notice 按 `kind` 分派。用**穷尽 switch** 而不是 `?.kind ===` 链：
          // `NoticeBody` 加新 kind 时，下面 `never` 那行会直接编译失败，逼我们同时
          // 更新 `session.CARD_KINDS`，否则搜索层会把卡片当成文本（看得见搜不到）。
          const body = item.body;
          switch (body?.kind) {
            case "config":
              return <ConfigCard config={body.data} error={body.error} />;
            case "help":
              return <HelpCard target={body.target} error={body.error} />;
            case "usage":
              return <UsageCard report={body.report} />;
            case "context":
              return <ContextCard data={body.data} error={body.error} />;
            case "compact":
              return (
                <CompactCard
                  body={body}
                  onRetry={onRetryCompact ? () => onRetryCompact(item.id) : undefined}
                  retryDisabled={compactRetryDisabled}
                />
              );
            default:
              if (body !== undefined) {
                const unhandled: never = body;
                void unhandled;
              }
          }
          // 没有载荷的就是普通文本提示（胶囊）。
          // 服务端 `thread/notice` 带 level：Warn（通道回退 / effort 降级）用琥珀色
          // 让人一眼看出「走了别的路」；本地 `/命令` 提示与 Info 保持既有中性胶囊。
          return (
            <div
              data-testid="notice"
              className={
                item.level === "Warn"
                  ? "my-1 max-w-full self-center rounded-md bg-amber-500/10 px-3 py-1 text-xs break-words text-amber-300"
                  : "my-1 max-w-full self-center rounded-md bg-raised/60 px-3 py-1 text-xs break-words text-fg-muted"
              }
            >
              <HighlightText text={item.text} query={query} />
            </div>
          );
        }
      case "reasoning":
        return (
          <ReasoningBlock
            text={text}
            streaming={streaming}
            query={query}
            searchRevealKey={searchRevealKey}
          />
        );
      case "thinking":
        return (
          <ReasoningBlock
            text={text}
            redacted={item.redacted}
            streaming={streaming}
            query={query}
            searchRevealKey={searchRevealKey}
          />
        );
      case "userMessage": {
        const incoming = parseIncomingSessionMessage(item.text);
        if (incoming) {
          return (
            <IncomingSessionBubble
              item={item}
              parsed={incoming}
              threadId={threadId}
              call={call}
              query={query}
              onOpenThread={onOpenThread}
              environmentLabelOf={environmentLabelOf}
              renderImage={(path) => (
                <BubbleImage path={path} threadId={threadId} call={call} />
              )}
              fileNameOf={fileNameOf}
            />
          );
        }
        return (
          <div
            data-user-bubble="true"
            className="my-1 min-w-0 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap break-words [overflow-wrap:anywhere] text-white"
          >
            {item.quotes && item.quotes.length > 0 && (
              <UserMessageQuotes quotes={item.quotes} onSelect={(q) => onQuoteSelect?.(q)} />
            )}
            {item.attachments && item.attachments.length > 0 && (
              <div className="mb-1 flex flex-wrap gap-1">
                {item.attachments.map((a) => (
                  <span
                    key={a.path}
                    className="max-w-full min-w-0 rounded bg-blue-700/60 px-1.5 py-0.5 text-xs truncate text-blue-50"
                    title={a.path}
                    data-testid="bubble-attachment"
                  >
                    {a.mime === "inode/directory"
                      ? a.path.endsWith("/")
                        ? a.path
                        : `${a.path}/`
                      : a.name || fileNameOf(a.path)}
                  </span>
                ))}
              </div>
            )}
            {item.images && item.images.length > 0 && (
              <div className="mb-1 flex flex-col gap-1">
                {item.images.map((img) => (
                  <BubbleImage key={img.path} path={img.path} threadId={threadId} call={call} />
                ))}
              </div>
            )}
            {/* 可划词区域只包正文：附件/图片/引用卡片都在它之外。 */}
            <span data-quotable="true" className="block">
              <UserMessageText text={item.text} links={item.links} query={query} />
            </span>
          </div>
        );
      }
      case "agentMessage":
        return (
          <div data-quotable="true">
            <AgentMessage text={text} query={query} />
          </div>
        );
      case "toolCall":
        return (
          <ToolCallRow
            item={item}
            threadId={threadId}
            call={call}
            onLoadFullItem={onLoadFullItem}
          />
        );
        default: {
          // Defensive: the server sent an item type this build does not know
          // about. Surface it rather than silently dropping the item.
          const unknown = item as { type?: string };
          return (
            <div className="my-1 font-mono text-xs text-fg-subtle">
              [unsupported item type: {unknown.type ?? "unknown"}]
            </div>
          );
        }
      }
    })();
    return (
      <div
        className="flex min-w-0 max-w-full shrink-0 flex-col"
        data-item-id={item.id}
        data-item-index={index}
        data-transcript-region={region}
      >
        {node}
      </div>
    );
  },
  // Compare the mutable primitive, never `item.text`.
  //
  // `index`/`region` 必须比较：它们决定 `data-item-index` / `data-transcript-region`，
  // 而测量层（`transcriptGeometry`）按这两个属性把 DOM 行映射回绝对序号与所属
  // 区域。前面插入一条消息会让后面所有行的绝对 index 平移；不重渲染就留着旧值，
  // 测量层会认为「这几行属于别的区间」，窗口化与锚点恢复随之错位。
  (prev, next) =>
    prev.item === next.item &&
    prev.text === next.text &&
    prev.query === next.query &&
    prev.index === next.index &&
    prev.region === next.region &&
    // 稳定引用（`App` 的 `useCallback`），比较它不会削弱 memo，却能保证
    // 换绑定时旧卡片拿不到新回调。
    prev.onLoadFullItem === next.onLoadFullItem &&
    // 跨会话来信跳转回调（宿主 `useCallback`，稳定引用）。
    prev.onOpenThread === next.onOpenThread &&
    prev.environmentLabelOf === next.environmentLabelOf &&
    // 重试回调与它的禁用位：禁用位会在压缩开始/结束、turn 起止时翻转，不比较就
    // 会让失败卡上的「重试」按钮停在旧的可点/不可点状态。
    prev.onRetryCompact === next.onRetryCompact &&
    prev.compactRetryDisabled === next.compactRetryDisabled &&
    // 引用卡片点击回调（宿主 `useCallback`，稳定引用）。
    prev.onQuoteSelect === next.onQuoteSelect &&
    // `streaming` 必须比较：`turn/completed` 只把它从 true 翻成 false、文本不变，
    // 不比较的话尾部思考块不会重绘，走马灯就永远收不拢。
    prev.streaming === next.streaming &&
    // 搜索命中指向思考块时的展开键：变了才需要重新走一遍「展开并滚动到命中」。
    prev.searchRevealKey === next.searchRevealKey,
);

/**
 * The live tail: the one item still being appended to in place, rendered with
 * the streaming *agent message's* markdown throttled.
 *
 * **Why this is a separate component and not a hook call inside `ChatView`.**
 * A throttle is stateful, and that state must not outlive the message it
 * belongs to. Called directly in `ChatView`, the hook is shared by whichever
 * item happens to be the tail, so when a *new* message takes the tail over
 * inside the same window, the hook still holds the *previous* message's text
 * and hands it to the new one: the next reply briefly renders as a copy of the
 * last one (observed: the second turn's message showed `answer-one`), and the
 * authoritative text only lands when the window elapses. `ChatView` re-renders
 * between those points, but the hook's `pending`/`shown` are keyed on nothing.
 * Keying this component by the tail's id remounts the throttle whenever the
 * tail changes hands, so it starts from the new message's own text — which is
 * also exactly the correct leading-edge render.
 *
 * Only the `agentMessage` tail is throttled. A non-agent tail (a
 * reasoning/thinking block) keeps flowing through `itemText(item)` unthrottled:
 * its whole text is a single block replaced per delta, throttling it buys
 * nothing, and freezing it would re-break the CoT-tail liveness that `0865bc6a`
 * deliberately fixed. The hook is still *called* unconditionally (rules of
 * hooks) but fed a constant `""` there, so it is inert — no timers, no state
 * churn — for a non-agent tail.
 */
function LiveTail({
  item,
  index,
  threadId,
  call,
  onLoadFullItem,
  onOpenThread,
  environmentLabelOf,
  query,
  onRetryCompact,
  compactRetryDisabled,
  activeReasoningId = null,
  activeReasoningReveal = null,
  onQuoteSelect,
}: {
  item: Item | NoticeItem | ReasoningItem;
  /** 该条在 `items` 里的绝对 index（tail 恒为 `items.length - 1`）。 */
  index: number;
  threadId: string | null;
  call: ImageReadCall;
  onLoadFullItem?: (itemId: string) => Promise<void>;
  onOpenThread?: (threadId: string, environment?: string) => void;
  environmentLabelOf?: (env: string) => string;
  query: string;
  onRetryCompact?: (noticeId: string) => void;
  compactRetryDisabled?: boolean;
  /** 当前仍在流式接收 delta 的思考块 id；只有它渲染走马灯。 */
  activeReasoningId?: string | null;
  /** 当前搜索命中落在思考块上时的展开键（`null` 表示命中不在思考块上）。 */
  activeReasoningReveal?: ActiveReasoningReveal;
  onQuoteSelect?: (quote: TextQuote) => void;
}) {
  const streamingAgent = item.type === "agentMessage";
  const throttled = useThrottledText(streamingAgent ? item.text : "");
  return (
    <ChatItem
      item={item}
      text={streamingAgent ? throttled : itemText(item)}
      threadId={threadId}
      call={call}
      onLoadFullItem={onLoadFullItem}
      onOpenThread={onOpenThread}
      environmentLabelOf={environmentLabelOf}
      query={query}
      index={index}
      region="tail"
      onRetryCompact={onRetryCompact}
      compactRetryDisabled={compactRetryDisabled}
      streaming={activeReasoningId !== null && item.id === activeReasoningId}
      searchRevealKey={
        activeReasoningReveal && item.id === activeReasoningReveal.itemId
          ? activeReasoningReveal.key
          : null
      }
      onQuoteSelect={onQuoteSelect}
    />
  );
}

/**
 * The mounted slice of settled history, `[start, end)`, above the streaming tail.
 *
 * Its whole purpose is to *not* re-render while only the tail grows. It bails
 * out whenever `items`, the window bounds and `structuralVersion` are all
 * unchanged; a pure text append touches none of them, so a long session performs
 * no work proportional to its length per delta. (`items` is mutated in place, so
 * the array identity never changes and this memo is what makes the window a
 * frozen subtree rather than a re-rendered one.)
 *
 * `start`/`end`/`total` are explicit because `items` is mutated in place: its
 * length changes without the array identity changing, so the memo cannot rely on
 * the array reference alone to notice that a new item appeared.
 *
 * `structuralVersion` is a **prop, not a `key`**: it only has to make this
 * component re-render *in place*. Keying it would remount the subtree instead
 * and wipe the local state of every child — a CoT the user expanded
 * (`ReasoningBlock`), a tool card they opened (`ToolCallCard`), a half-typed
 * interjection draft — on every `item/started` / `item/completed` / tool event,
 * and would re-issue each prefix bubble's image read. Re-rendering in place is
 * also cheaper: each `ChatItem` still memoizes on its own `item` (and `text`),
 * so only the items that actually moved re-render, whereas a remount re-parses
 * every prefix message's markdown.
 */
const HistoryWindow = memo(
  function HistoryWindow({
    items,
    total,
    start,
    end,
    threadId,
    call,
    onLoadFullItem,
    onOpenThread,
    environmentLabelOf,
    query,
    onRetryCompact,
    compactRetryDisabled,
    activeReasoningReveal = null,
    onQuoteSelect,
  }: {
    items: (Item | NoticeItem | ReasoningItem)[];
    /** `items.length`。数组原地变更，长度变而身份不变，必须单独传。 */
    total: number;
    /** 挂载区起点（含）。 */
    start: number;
    /** 逻辑终点（**排他**），可等于 `total`（此时含尾部那条）。 */
    end: number;
    threadId: string | null;
    call: ImageReadCall;
    onLoadFullItem?: (itemId: string) => Promise<void>;
    onOpenThread?: (threadId: string, environment?: string) => void;
    environmentLabelOf?: (env: string) => string;
    /**
     * Not read by the component body — it exists so the memo comparator below
     * can see the bump and re-render this subtree in place. It is a prop rather
     * than a `key` for the reasons in the doc comment above.
     */
    structuralVersion: number;
    /** 搜索关键词，透传给每条消息。 */
    query: string;
    onRetryCompact?: (noticeId: string) => void;
    compactRetryDisabled?: boolean;
    /** 当前搜索命中落在思考块上时的展开键（`null` 表示命中不在思考块上）。 */
    activeReasoningReveal?: ActiveReasoningReveal;
    onQuoteSelect?: (quote: TextQuote) => void;
  }) {
    // `end` 是逻辑终点，**含**尾部那条；尾部恒由 `LiveTail` 单独渲染，
    // 所以这里要 `Math.min(end, total - 1)`。漏掉这个 clamp，`end === total` 时
    // 最后一条会被渲染两次（React key 相同，控制台直接报错）。
    const stop = Math.min(end, total - 1);
    const from = Math.min(start, stop);
    const out = [];
    for (let i = from; i < stop; i += 1) {
      const it = items[i];
      // 窗口边界可能落在一次原地替换的中间帧上；`undefined` 直接跳过，
      // 不要渲染出一个没有 id 的空条目。
      if (!it) continue;
      out.push(
        <ChatItem
          key={it.id ?? i}
          item={it}
          text={itemText(it)}
          threadId={threadId}
          call={call}
          onLoadFullItem={onLoadFullItem}
          onOpenThread={onOpenThread}
          environmentLabelOf={environmentLabelOf}
          query={query}
          index={i}
          region="history"
          onRetryCompact={onRetryCompact}
          compactRetryDisabled={compactRetryDisabled}
          searchRevealKey={
            activeReasoningReveal && it.id === activeReasoningReveal.itemId
              ? activeReasoningReveal.key
              : null
          }
          onQuoteSelect={onQuoteSelect}
        />,
      );
    }
    return <>{out}</>;
  },
  // `items`/window bounds unchanged + no structural change ⇒ nothing above moved.
  (prev, next) =>
    prev.items === next.items &&
    prev.total === next.total &&
    prev.start === next.start &&
    prev.end === next.end &&
    prev.structuralVersion === next.structuralVersion &&
    prev.threadId === next.threadId &&
    prev.call === next.call &&
    prev.onLoadFullItem === next.onLoadFullItem &&
    prev.onOpenThread === next.onOpenThread &&
    prev.environmentLabelOf === next.environmentLabelOf &&
    prev.query === next.query &&
    prev.onRetryCompact === next.onRetryCompact &&
    prev.compactRetryDisabled === next.compactRetryDisabled &&
    prev.activeReasoningReveal?.itemId === next.activeReasoningReveal?.itemId &&
    prev.activeReasoningReveal?.key === next.activeReasoningReveal?.key &&
    prev.onQuoteSelect === next.onQuoteSelect,
);

/**
 * 按回合块渲染的已挂载窗口（仅 `collapsibleTurnProcess === true` 时启用）。
 *
 * 与 `HistoryWindow` 的窗口口径完全一致：挂载区间 `[from, stop)`，其中
 * `stop = min(end, total - 1)`；尾部那条（`total - 1`）恒以 `LiveTail` 形态渲染
 * 以保留流式节流，所以它**不受窗口边界约束**（与主线一致：LiveTail 永远挂载）。
 *
 * 与 `HistoryWindow` 的差异只在块的排布：`turn` 块把 `processIndices` 收进
 * `TurnProcessFold`，`standalone` / 用户气泡 / 最终报告 / trailing 仍平铺。
 * 折叠态由 `TurnProcessFold` 自己条件不挂载 children，这里只决定是否渲染外壳。
 *
 * 这里**刻意不 memo**：与 `HistoryWindow` 不同，`LiveTail` 就在这棵子树里，
 * 纯文本 delta 必须能穿透到它（否则流式文本会冻结）。每个 `ChatItem` 自身
 * 仍按 `(item, text, index, ...)` memo，settled 行不会因为 tail 增长而重渲染。
 */
function GroupedHistoryWindow({
  items,
  start,
  end,
  blocks,
  projection,
  manualOverrides,
  onToggleFold,
  turnTimings,
  threadId,
  call,
  onLoadFullItem,
  onOpenThread,
  environmentLabelOf,
  query,
  onRetryCompact,
  compactRetryDisabled,
  activeReasoningId,
  activeReasoningReveal = null,
  onQuoteSelect,
}: {
  items: (Item | NoticeItem | ReasoningItem)[];
  start: number;
  end: number;
  blocks: readonly TranscriptBlock[];
  projection: VisibleTranscriptProjection;
  manualOverrides: ReadonlyMap<string, boolean>;
  onToggleFold: (groupKey: string, expanded: boolean, source?: TurnProcessToggleSource) => void;
  turnTimings?: ReadonlyMap<string, TurnTiming>;
  threadId: string | null;
  call: ImageReadCall;
  onLoadFullItem?: (itemId: string) => Promise<void>;
  onOpenThread?: (threadId: string, environment?: string) => void;
  environmentLabelOf?: (env: string) => string;
  query: string;
  onRetryCompact?: (noticeId: string) => void;
  compactRetryDisabled?: boolean;
  activeReasoningId?: string | null;
  /** 当前搜索命中落在思考块上时的展开键（`null` 表示命中不在思考块上）。 */
  activeReasoningReveal?: ActiveReasoningReveal;
  onQuoteSelect?: (quote: TextQuote) => void;
}) {
  // 折叠模式下窗口化工作在**可见条目坐标**上（`visibleRawIndices` 的位置），
  // 而不是原始 `items` 下标：被折叠的 `processIndices` 在投影里不存在，
  // 因此既不占 spacer 高度、也不消耗 `maxMounted` 挂载预算。
  const visibleTotal = projection.visibleRawIndices.length;
  const stop = Math.min(end, Math.max(visibleTotal - 1, 0));
  const from = Math.min(start, stop);
  // 与 `HistoryWindow` 同口径的挂载区；尾部那条恒挂载（LiveTail）。
  const visible = (rawIndex: number) => {
    const pos = projection.rawToVisible[rawIndex] ?? -1;
    if (pos < 0) return false;
    return (pos >= from && pos < stop) || pos === visibleTotal - 1;
  };

  const renderRow = (rawIndex: number): ReactNode => {
    const it = items[rawIndex];
    const pos = projection.rawToVisible[rawIndex] ?? -1;
    if (!it || pos < 0) return null;
    if (pos === visibleTotal - 1) {
      return (
        <LiveTail
          key={it.id ?? "tail"}
          item={it}
          index={pos}
          threadId={threadId}
          call={call}
          onLoadFullItem={onLoadFullItem}
          onOpenThread={onOpenThread}
          environmentLabelOf={environmentLabelOf}
          query={query}
          onRetryCompact={onRetryCompact}
          compactRetryDisabled={compactRetryDisabled}
          activeReasoningId={activeReasoningId}
          activeReasoningReveal={activeReasoningReveal}
          onQuoteSelect={onQuoteSelect}
        />
      );
    }
    return (
      <ChatItem
        key={it.id ?? rawIndex}
        item={it}
        text={itemText(it)}
        threadId={threadId}
        call={call}
        onLoadFullItem={onLoadFullItem}
        onOpenThread={onOpenThread}
        environmentLabelOf={environmentLabelOf}
        query={query}
        index={pos}
        region="history"
        onRetryCompact={onRetryCompact}
        compactRetryDisabled={compactRetryDisabled}
        searchRevealKey={
          activeReasoningReveal && it.id === activeReasoningReveal.itemId
            ? activeReasoningReveal.key
            : null
        }
        onQuoteSelect={onQuoteSelect}
      />
    );
  };

  const out: ReactNode[] = [];
  for (const block of blocks) {
    if (block.kind === "standalone") {
      if (visible(block.index)) out.push(renderRow(block.index));
      continue;
    }

    const { groupKey, userIndex, processIndices, finalReportIndex, trailingIndices } = block;

    if (visible(userIndex)) out.push(renderRow(userIndex));

    // 过程区：用户气泡或任一过程项落在挂载区就渲染折叠外壳（块可横跨窗口边界，
    // 只裁剪到区间内的下标，不整块丢弃）。默认展开态由 `isActive` 决定：
    // 进行中回合展开、已完结回合收起；`manualOverrides`（用户点击 / 搜索或锚点
    // 自动展开）优先。
    if (processIndices.length > 0) {
      const expanded = manualOverrides.get(groupKey) ?? block.isActive;
      // 折叠态下过程项不在可见投影里，因此 `visibleProcess` 必然为空：
      // `showFold` 只取决于该回合的 `userMessage` 是否在窗内，折叠条紧随其后。
      const visibleProcess = expanded ? processIndices.filter(visible) : [];
      const showFold = visible(userIndex) || visibleProcess.length > 0;
      if (showFold) {
        out.push(
          <TurnProcessFold
            key={`__fold__:${groupKey}`}
            groupKey={groupKey}
            isActive={block.isActive}
            expanded={expanded}
            onToggle={(source) => onToggleFold(groupKey, !expanded, source)}
            timing={block.turnId !== null ? (turnTimings?.get(block.turnId) ?? null) : null}
            stepCount={processIndices.length}
            toolCallCount={block.toolCallCount}
          >
            {expanded ? visibleProcess.map(renderRow) : null}
          </TurnProcessFold>,
        );
      }
    }

    if (finalReportIndex !== null && visible(finalReportIndex)) {
      out.push(renderRow(finalReportIndex));
    }
    for (const index of trailingIndices) {
      if (visible(index)) out.push(renderRow(index));
    }
  }

  return <>{out}</>;
}

/**
 * 空的折叠覆盖表。模块级常量，保证「本会话没有手动覆盖」时引用稳定，
 * 不会每次渲染换新 Map 把依赖它的 effect 抖成每帧重跑。
 */
const EMPTY_FOLD_OVERRIDES: ReadonlyMap<string, boolean> = new Map();

/**
 * `requestFocus` 对位目标行时给视口顶留出的呼吸间距（px）。
 * 目标用户气泡顶边不会死贴滚动容器顶边（Spec §3.5）。
 */
const FOCUS_JUMP_OFFSET_PX = 12;

/**
 * 在当前挂载区里按 id 找行节点。
 *
 * 不用属性选择器：id 来自服务端，引号/逗号会破坏语法；`CSS.escape` 在 jsdom
 * 下不存在（测试环境会直接抛错）。扫描一遍更稳（与锚点恢复一致）。
 */
function findMountedItem(el: HTMLElement | null, itemId: string): HTMLElement | null {
  if (el === null) return null;
  return (
    Array.from(el.querySelectorAll<HTMLElement>("[data-item-id]")).find(
      (n) => n.dataset.itemId === itemId,
    ) ?? null
  );
}

/// How each retry cause is worded in the amber retry banner. Kept as a lookup so
/// adding a cause is a one-line change instead of another ternary branch.
/**
 * 重试原因的说法。存 key 而不是文案：模块级常量在语言切换后不会重新求值，
 * 渲染期按当前 locale 取（`chat.retryCause.*` 两种语言都是英文，见 shell.ts）。
 */
const RETRY_CAUSE_KEYS: Record<
  RetryCause,
  | "chat.retryCause.idle_stall"
  | "chat.retryCause.request_timeout"
  | "chat.retryCause.rate_limited"
  | "chat.retryCause.server_error"
  | "chat.retryCause.network_error"
> = {
  idle_stall: "chat.retryCause.idle_stall",
  request_timeout: "chat.retryCause.request_timeout",
  rate_limited: "chat.retryCause.rate_limited",
  server_error: "chat.retryCause.server_error",
  network_error: "chat.retryCause.network_error",
};

export function ChatView({
  items,
  error,
  retrying,
  threadId = null,
  call,
  onLoadFullItem,
  onOpenThread,
  environmentLabelOf,
  structuralVersion = 0,
  textVersion = 0,
  query = "",
  scrollerRef,
  captureViewRef,
  anchor,
  onRememberView,
  syncing = false,
  syncError = null,
  onRetrySync,
  onRetryCompact,
  compactRetryDisabled = false,
  isRemote = false,
  windowApiRef,
  activeHit,
  hasOlder = false,
  loadingOlder = false,
  olderError = null,
  onLoadOlder,
  activeReasoningId = null,
  collapsibleTurnProcess = false,
  turnActive = false,
  activeTurnId = null,
  turnTimings,
  enableTextSelection = false,
  canAskSide = false,
  pendingQuotes = [],
  activeQuoteId = null,
  onAddQuote,
  onAskSideQuote,
  onUpdateQuoteComment,
  onDeleteQuote,
  onCloseQuoteComment,
  quoteFocusRequest = null,
}: {
  items: (Item | NoticeItem | ReasoningItem)[];
  error?: string | null;
  retrying?: { attempt: number; max: number; cause: RetryCause } | null;
  /** 当前会话 id，透传给气泡/工具卡读取图片；`null`（无会话）时不读取。 */
  threadId?: string | null;
  /**
   * 宿主注入的图片读取接缝（`App` 的 `imageCall`）。**必须稳定引用**：它进
   * `useImageData` 的依赖数组，每次渲染换新身份会让每张图重新分片拉取。
   */
  call?: ImageReadCall;
  /**
   * 展开被截断的 `toolCall` 时按需取全文（`App` 的 `loadFullToolItem`）。
   *
   * 同样**必须稳定引用**：它透传到 memo 化的 `ToolCallRow`。手机端传，桌面端/旁支
   * 不传——桌面端从不发 `compactToolCalls`，条目不会带 `truncated`。
   */
  onLoadFullItem?: (itemId: string) => Promise<void>;
  /**
   * 点击跨会话来信气泡的来源徽标时跳转到对应会话（宿主用 `selectThread`）；
   * 跨端来信带上来源环境，宿主据此先切槽位再选会话（spec §5.2）。
   */
  onOpenThread?: (threadId: string, environment?: string) => void;
  environmentLabelOf?: (env: string) => string;
  /**
   * Bumped by `Session` when the transcript's *structure* changes (a slot is
   * replaced, an item inserted or removed). Passed into the frozen prefix as a
   * prop so a structural change re-renders it **in place** while a pure text
   * append skips it entirely; a `key` would remount it and wipe child state.
   */
  structuralVersion?: number;
  /**
   * Bumped by `Session` when **visible text grows in place** (a streamed delta on
   * an agent message, or reasoning text on the open CoT block).
   *
   * 跟随贴底需要「用户看得见的东西变长了」这个信号，而它**不能**从尾部项的
   * 文本推导：服务端会在仍在流式的回答之后插入 CoT 块 / 工具卡（`translate.rs`
   * 的 `ThinkingBlock` / `ToolCall` 两条臂），此时回答被顶到 `length - 2`，
   * 「尾部文本」恒为空，effect 不再重跑，视口就冻在原地——新内容全落在可视区
   * 下方，切走再切回（重挂载强制贴底）才又出现。传 `0` 表示「不跟踪纯文本」，
   * 旁支（服务端只读快照）用这个值。
   */
  textVersion?: number;
  /** 搜索关键词（已防抖）。空串表示未在搜索，不产生任何 mark。 */
  query?: string;
  /**
   * 把内部的滚动容器**借给**宿主（搜索要读它的 scrollTop/clientHeight 判断
   * "当前视口"），与内部 `useStickToBottom` 的 ref 指向同一个元素。
   */
  scrollerRef?: RefObject<HTMLDivElement | null>;
  /** 切换前同步采集，避免最后一个滚动帧被新会话提交取消。 */
  captureViewRef?: RefObject<(() => void) | null>;
  /**
   * 该会话上次离开时的阅读位置；`null` = 离开时贴底，`undefined` = 从没记过。
   * 由宿主按 `threadId` 提供（见 `App` 的 `anchorFor`）。
   */
  anchor?: ViewAnchor | null;
  /**
   * 滚动时上报当前位置。签名带 `threadId` 是为了让"切换前的最后一次采集"仍归属
   * 到旧会话——切换之后 DOM 里已经是新内容，闭包再读当前 id 就错位了。
   */
  onRememberView?: (threadId: string, anchor: ViewAnchor | null) => void;
  /**
   * 这条会话的内容是否仍在从服务端补齐（`ThreadView.syncState === "syncing"`）。
   *
   * 恢复阅读位置必须能区分两种"找不到锚点"：内容**还没到**（回放分帧到达，
   * 中途的帧可能不含锚点那条消息）与锚点**真的没了**（被删/历史被截断）。
   * 前者要继续等，后者才回退到底部。只靠 DOM 猜不出来。
   */
  /**
   * 可选的出口：把窗口 API 交给宿主，供搜索跳转等命令式开窗使用。
   *
   * 用 ref 而不是 props 回调：`requestFocus` 的身份必须稳定，且宿主要在
   * **事件处理器里**调用它，不能靠 props 变化驱动。
   */
  windowApiRef?: { current: TranscriptWindowApi | null };
  /**
   * 搜索的当前命中。命中多半未挂载（窗口化），所以这里只负责**给已挂载的
   * 那个 `mark` 打标**；未挂载时由宿主先开窗，挂载后再生效。
   */
  activeHit?: { itemId: string; offset: number } | null;
  syncing?: boolean;
  /**
   * 对账失败的原因（`ThreadView.syncError`）。仅 `syncState === "failed"` 时非空。
   */
  syncError?: string | null;
  /**
   * 失败态的「重试」回调。宿主应传 `() => selectThread(id, { forceResume: true })`：
   * `forceResume` 会跳过 `selectThread` 的全部早退，是唯一可靠的强制重同步路径。
   */
  onRetrySync?: () => void;
  /**
   * `/compact` 失败卡上的「重试」。参数是该卡自己的 notice id，宿主据此把同一张
   * 卡原地切回 `running` 再重发 `thread/compact`。
   */
  onRetryCompact?: (noticeId: string) => void;
  /** 本会话正在压缩或在跑一轮时，置灰失败卡上的「重试」。 */
  compactRetryDisabled?: boolean;
  /**
   * 是否远端（手机）客户端。**只有远端才渲染骨架屏**——桌面端没有本地缓存、
   * 内容恒来自服务端，加骨架会改变既有观感（设计 §4.3 判定顺序第二条）。
   */
  isRemote?: boolean;
  /**
   * 前面是否还有未加载的更早历史（远端只读尾部冷开 / 裁剪缓存复用后为 `true`）。
   *
   * 由 `App.tsx` 的 `ThreadView.hasOlder` 提供；桌面端与已加载完整的会话恒为
   * `false`，此时本组件**不渲染任何新节点**（零视觉变化）。
   */
  hasOlder?: boolean;
  /** 是否正在向上翻页加载更早历史（命中时为真，用于防重入与呈现加载态）。 */
  loadingOlder?: boolean;
  /** 上次向上翻页失败的原因；非 null 时呈现错误与「重试」。 */
  olderError?: string | null;
  /**
   * 请求加载一屏更早历史。滚动到顶时自动调用，也由顶部状态条的按钮手动调用。
   *
   * 宿主负责防重入与竞态校验（`App.loadOlderItems`）；本组件在
   * `loadingOlder` 为真时**绝不**再调它。
   */
  onLoadOlder?: () => void;
  /**
   * 当前仍在流式接收 CoT delta 的思考块 id（`Session.activeReasoningId`）。
   * 只有尾部这一条拿到 `streaming = true`；历史窗口恒为 `false`，保持冻结不重绘。
   */
  activeReasoningId?: string | null;
  /**
   * 可折叠执行过程模式（主对话流默认开启，旁支 `SideChatPanel` 不传即平铺）：
   * `true` 时按回合分组渲染（进行中展开执行过程、结束后自动折叠），`false` 时
   * 完全走既有 `<HistoryWindow>` + `<LiveTail>` 路径，不调用归组函数、不加任何节点。
   */
  collapsibleTurnProcess?: boolean;
  /** 当前是否有回合在执行中（`Session.turnActive`）。`collapsibleTurnProcess` 模式下参与归组。 */
  turnActive?: boolean;
  /** 当前活跃回合的服务端 id（`Session.activeTurnId`），用于绑定本地乐观气泡。 */
  activeTurnId?: string | null;
  /** 按 `turnId` 索引的耗时表（`Session.turnTimings`）。无记录时折叠区降级为步数文案。 */
  turnTimings?: ReadonlyMap<string, TurnTiming>;
  /** 是否启用桌面端划词气泡（主会话桌面为 true；旁支 / 移动端为 false）。 */
  enableTextSelection?: boolean;
  /** 划词气泡的「在侧边聊天中提问」是否可用。 */
  canAskSide?: boolean;
  /** 当前待发引用附件（输入框里的引用芯片同源）。 */
  pendingQuotes?: PendingQuote[];
  /** 当前激活高亮的引用 id（打开评论浮层）。 */
  activeQuoteId?: string | null;
  /** 划词气泡「添加到对话」：宿主创建一条 `PendingQuote`。 */
  onAddQuote?: (quote: Omit<PendingQuote, "id" | "comment">) => void;
  /** 划词气泡「在侧边聊天中提问」。 */
  onAskSideQuote?: (quote: PendingSideQuote) => void;
  /** 评论浮层保存：写回（或清空）该引用的 `comment`。 */
  onUpdateQuoteComment?: (id: string, comment: string | undefined) => void;
  /** 评论浮层删除该引用附件。 */
  onDeleteQuote?: (id: string) => void;
  /** 评论浮层取消 / 关闭。 */
  onCloseQuoteComment?: () => void;
  /**
   * 宿主请求定位/强调某条引用（点击引用芯片、或点击已发送消息里的引用卡片）。
   * `mode: "edit"` 打开评论浮层；`mode: "flash"` 短暂强调 2000ms。
   */
  quoteFocusRequest?: {
    seq: number;
    itemId: string;
    quote: Pick<PendingQuote, "text" | "prefix" | "suffix"> & { textOffset?: number };
    mode: "edit" | "flash";
    quoteId?: string;
  } | null;
}) {
  const { t } = useI18n();
  // 布局归属 = **只有会话身份**。换会话时上一条的位置不属于这一条（继承它正是
  // 「切到等长会话却停在中段」的成因），所以必须重建协调器。
  //
  // 但**不能把内容版本放进归属**：`textVersion` 每个 token 都变，`structuralVersion`
  // 每次追加 item 也变，而协调器重建会把 `followingIntent` 复位成 true、把阅读
  // 锚点丢掉。用户上翻历史后只要还有东西流进来，每个 delta 都会被重新判定为
  // 「在跟随」并拽回底部——实测本用例落在贴底 13224 而不是锚点纠正后的 5300。
  // 内容增长要的是「重新测量」，那是 `planLayout` 的 `generation`，不是新归属。
  const layoutOwnerKey = threadId ?? "none";
  // 布局变化（图片迟到、工具卡展开、窗口旋转、渲染后 spacing 收敛）必须回到同一个
  // 决策者。交给 `planLayout` 是因为它内部就是「读几何 → 协调器决策 → 唯一写入」；
  // 直接回调 React setState 只会引入新的一帧而不解决位置。
  // `onLayoutChange` 用 ref 转达（hook 内部按 ref 读），所以这里传一个稳定函数。
  const layoutTickRef = useRef<() => void>(() => {});
  const userScrollTickRef = useRef<() => void>(() => {});

  // 未挂载区的高度估算（Spec §4.4 第 1 条）。
  //
  // 账本属于**布局归属**而不是组件实例：上一条会话的消息高度对这条毫无意义，
  // 沿用就会让短会话继承长会话的中位数，切过去的第一屏 spacer 按错误高度预留，
  // 滚动条比例与跳转位置一起失真（实测换会话后 spacer 仍是 5600px）。
  // `layoutOwnerKey` 变化即换新账本；旧的那本随闭包被回收，不做全局缓存。
  const windowBook = useMemo(() => createHeightBook(), [layoutOwnerKey]);

  // 测量当前视口。`elRef` 在下面才声明，但闭包只在 rAF 里执行，那时已赋值。
  //
  // 两条口径都在 `measureTranscript` 里钉住：绝对 index 直接读 DOM 属性
  // （`tail` 不在历史窗口内，旧实现 `window.start + 相对序号` 会把边界比错），
  // 历史 gap 只由历史区行计算（恒挂的 LiveTail 会把首末挂载行撑到视口内，
  // 读成「已覆盖」后不再开窗，必须切走再切回才补上）。
  const measureVisible = useCallback((): WindowMeasurement | null => {
    const el = elRef.current;
    // 未布局（jsdom、首帧、`scrollHeight` 为 0）时返回 null：`nextWindow` 会保持
    // 跟随且不翻页。这条守卫同时让测试能确定地断言首屏条数。
    if (!el || el.scrollHeight === 0) return null;
    return measureTranscript(el);
  }, []);

  // ---- 可折叠执行过程（主对话流默认开启）----------------------------------------
  //
  // 以下整段只在 `collapsibleTurnProcess === true` 时生效。`false`（默认）时：
  // - `blocks` 恒为 `null`（不调用 `groupTranscriptByTurn`，归组零开销）；
  // - 渲染走原 `<HistoryWindow>` + `<LiveTail>` 分支，不新增任何 DOM 节点。
  //
  // 折叠状态机（spec §3.5.1）：
  // - 默认展开态由块的 `isActive` 决定（进行中展开、已完结收起）；
  // - `manualOverrides` 保存用户点击 / 搜索自动展开这类显式覆盖，按 `threadId`
  //   隔离（换会话清空）；
  // - `turnActive` 从 `true -> false` 时清除当前活跃回合的手动覆盖，让回合结束
  //   自动收起，并 `followIfAtBottom()`（贴底时保持看到最终报告）后 `planLayout()`。
  //
  // 这些状态必须**先于** `anchorIds` / `useTranscriptWindow` 计算：窗口化工作在
  // 「可见条目投影」（`projection`）坐标上，依赖 `blocks` + `manualOverrides`。
  const [overrideState, setOverrideState] = useState<{
    owner: string | null;
    overrides: Map<string, boolean>;
  }>(() => ({ owner: threadId, overrides: new Map() }));
  // 换会话重置：用 `threadId` 归属而非 effect，保证渲染期就读到本会话的覆盖表，
  // 不会闪现上一条会话的展开态。空表是模块级常量，保证换成空表时引用稳定。
  const manualOverrides: ReadonlyMap<string, boolean> =
    overrideState.owner === threadId ? overrideState.overrides : EMPTY_FOLD_OVERRIDES;

  const setFoldExpanded = useCallback(
    (groupKey: string, expanded: boolean) => {
      setOverrideState((prev) => {
        const next = prev.owner === threadId ? new Map(prev.overrides) : new Map<string, boolean>();
        next.set(groupKey, expanded);
        return { owner: threadId, overrides: next };
      });
    },
    [threadId],
  );

  const blocks = useMemo(
    () =>
      collapsibleTurnProcess
        ? groupTranscriptByTurn(items, { turnActive, activeTurnId })
        : null,
    // `items` 原地变更（`Session.apply` 直接改它），引用不变；`items.length` 与
    // `structuralVersion` 覆盖结构性增删换槽。纯文本增长不改块结构，不需要重算。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [collapsibleTurnProcess, items, items.length, structuralVersion, turnActive, activeTurnId],
  );
  // `blocks` / `items` 在本回调里按 ref 读取最新的，避免 `toggleFold` 的身份
  // 每次内容变化都重建（`items` 还是同一实例原地变更）。
  const blocksRef = useRef<TranscriptBlock[] | null>(null);
  blocksRef.current = blocks;

  // 折叠模式下的「可见条目投影」：窗口化、spacer 估算、几何测量与位置索引都
  // 工作在 `visibleRawIndices` 的可见坐标上，被折叠的过程项不占高度也不耗 DOM
  // 预算（spec §2.2）。`collapsibleTurnProcess === false` 时为 `null`，100% 走原
  // 扁平路径。外部入口仍传原始 `items` 下标，经 `rawToVisible` O(1) 映射。
  const projection = useMemo(
    () => (blocks ? projectVisibleTranscript(blocks, manualOverrides, items.length) : null),
    [blocks, manualOverrides, items.length],
  );
  const projectionRef = useRef<VisibleTranscriptProjection | null>(null);
  projectionRef.current = projection;
  const windowItemCount = projection ? projection.visibleRawIndices.length : items.length;

  // 条目 id 顺序：视口落进未挂载区间时，用它把 `scrollTop` 换算成条号并发一次
  // focus。依赖 `items.length` 而不是 `items`：`items` 是同一个数组实例原地变化，
  // 按引用比较永远不会更新；长度变化已经覆盖「结构性增删」，而纯文本增长不影响
  // 条号对应关系。折叠模式下取**可见条目**的 id，与窗口坐标系保持一致。
  const anchorIds = useMemo(
    () =>
      projection
        ? projection.visibleRawIndices.map((idx) => items[idx]?.id ?? "")
        : items.map((it) => it.id ?? ""),
    // `items` 是同一个数组实例原地变化（`Session.apply` 直接改它），按引用做依赖
    // 等于永不更新；`items.length` 覆盖结构性增删，`structuralVersion` 覆盖「同长度
    // 换槽」。纯文本增长不改变 id 顺序，不需要重建。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [projection, items.length, structuralVersion, threadId],
  );

  // 窗口 hook 必须先于滚动 hook：滚动 hook 的 `windowSignature` 要读 `win.start`/
  // `win.end`，让 `ResizeObserver` 的观察集合只在条目集合可能变化时重扫，而不是
  // 每次纯文本 delta 都全量 `querySelectorAll`。而窗口 hook 又要读滚动协调器的
  // 「是否跟随」——用 ref 打一通：`following` 只在 rAF 里经 ref 读取，不在渲染期求值。
  const followingIntentRef = useRef<() => boolean>(() => true);
  // 这里**不传** `focus` prop：锚点恢复（Task 10）与搜索跳转（Task 11）都走
  // 命令式的一次性 `requestFocus()`。传 `focus={ref.current}` 属于渲染期读可变
  // 值，且值恒为 null，等于给 hook 加一条走不通的分支。
  // `requestFocus` 由 Task 10（锚点恢复）与 Task 11（搜索跳转）消费；现在不取，
  // 否则 `noUnusedLocals` 会报错。
  const windowApi = useTranscriptWindow({
    itemCount: windowItemCount,
    threadId,
    measure: measureVisible,
    book: windowBook,
    following: () => followingIntentRef.current(),
    anchorIds,
  });
  const { window: win, nudge, requestFocus } = windowApi;

  const scrollApi = useTranscriptScroll({
    ownerKey: layoutOwnerKey,
    onUserScroll: () => userScrollTickRef.current(),
    onLayoutChange: () => layoutTickRef.current(),
    // 只有条目集合可能变化的输入才触发观察集合重扫：纯文本 delta（`textVersion`）
    // 不改这些，不重扫 DOM。`manualOverrides`：折叠切换会改变挂载的 `[data-item-id]`
    // 集合（过程项卸载/挂载），必须重扫观察集合并同步窗口尺寸。
    windowSignature: [
      threadId,
      win.start,
      win.end,
      structuralVersion,
      items.length,
      collapsibleTurnProcess,
      manualOverrides,
    ],
  });
  const {
    ref: attachScroller,
    scrollToBottom,
    followIfAtBottom,
    releaseFollow,
    isFollowing,
    requestRestore,
    holdAnchor,
    planLayout,
    hasPendingRestore,
    isSmoothScrolling,
  } = scrollApi;
  followingIntentRef.current = isFollowing;
  // 滚动驱动窗口翻页：只接 `useTranscriptScroll` 过滤程序化回声后的 `onUserScroll`，
  // 避免 `planLayout()` 写 `el.scrollTop` 触发的回声反复调用 `nudge()` 清空收敛预算。
  userScrollTickRef.current = () => nudge();

  // 合并 ref：同一个 DOM 节点交给两方。依赖是两个 ref 本身（稳定引用），
  // 所以不会每次渲染都重设。
  const setScroller = useCallback(
    (el: HTMLDivElement | null) => {
      elRef.current = el;
      attachScroller(el);
      if (scrollerRef) scrollerRef.current = el;
    },
    [attachScroller, scrollerRef],
  );

  // `items` is `session.items` — the same array instance for the whole session,
  // mutated in place (push / items[i] = x). React compares deps with Object.is,
  // so depending on `items` would never re-run this effect when a streamed delta
  // appends text. Depend on values that actually change instead: the item count
  // and the trailing agent text.
  const lastItem = items[items.length - 1];
  const lastText = lastItem && lastItem.type === "agentMessage" ? lastItem.text : "";
  // The live tail is rendered outside the frozen prefix. `tail` is `undefined`
  // for an empty transcript, which is how the prefix's `count` of -1 is guarded.
  // The tail's text is re-read below on every render (via `itemText`): it is the
  // item `Session` appends to in place, so the memo inside `ChatItem` would
  // otherwise never see it move.
  const tail = items.length > 0 ? items[items.length - 1] : undefined;
  const effectiveCall = call ?? NO_CALL;

  // 底部收起时需要锚定的目标（`keepBottom` 为贴底保位；否则按 `itemId` 回到
  // 该回合的用户消息）。由 `toggleFold` 写入，并由紧随其后的 `useLayoutEffect`
  // 在折叠提交后消费一次并清空。
  const BOTTOM_COLLAPSE_OFFSET_PX = 12;
  const pendingBottomCollapseRef = useRef<{
    itemId: string;
    index: number;
    keepBottom: boolean;
  } | null>(null);

  const toggleFold = useCallback(
    (groupKey: string, expanded: boolean, source: TurnProcessToggleSource = "top") => {
      if (!expanded && source === "bottom") {
        if (isFollowing()) {
          pendingBottomCollapseRef.current = { itemId: "", index: -1, keepBottom: true };
        } else {
          const block = blocksRef.current?.find(
            (b) => b.kind === "turn" && b.groupKey === groupKey,
          );
          if (block && block.kind === "turn") {
            const userItem = itemsRef.current[block.userIndex];
            const reportItem =
              block.finalReportIndex !== null
                ? itemsRef.current[block.finalReportIndex]
                : undefined;
            const anchorItem = userItem?.id ? userItem : reportItem;
            const anchorIndex = userItem?.id
              ? block.userIndex
              : (block.finalReportIndex ?? block.userIndex);
            if (anchorItem?.id) {
              pendingBottomCollapseRef.current = {
                itemId: anchorItem.id,
                index: anchorIndex,
                keepBottom: false,
              };
            }
          }
        }
      }
      setFoldExpanded(groupKey, expanded);
    },
    [isFollowing, setFoldExpanded],
  );

  const prevTurnActiveRef = useRef(turnActive);
  const prevBlocksRef = useRef<TranscriptBlock[] | null>(null);
  // 换会话：上一条会话的 `manualOverrides` 不属于这条会话（spec §3.5.1 按
  // threadId 隔离）。渲染期已用 `owner === threadId` 回退为空表兜底（首帧不会
  // 闪现旧会话的展开态）；这里只在折叠模式打开时把归属表重置到新会话，避免
  // 切回旧会话时复活旧覆盖。`collapsibleTurnProcess === false` 时**不做任何 state
  // 更新**（spec §3.5.3）。
  // 注意这里**不再**清 `prevBlocksRef`：它在下面的 layout effect 里统一推进，
  // 否则 owner 变化触发的第二轮 effect 会把刚记下的块列表抹成 null，切进活跃
  // 会话后回合结束时找不到 `ended` 组、自动折叠失效。
  useLayoutEffect(() => {
    if (!collapsibleTurnProcess) return;
    if (overrideState.owner === threadId) return;
    setOverrideState({ owner: threadId, overrides: new Map() });
  }, [collapsibleTurnProcess, threadId, overrideState.owner]);

  const prevThreadForFoldRef = useRef(threadId);
  useLayoutEffect(() => {
    const wasActive = prevTurnActiveRef.current;
    prevTurnActiveRef.current = turnActive;
    const prevBlocks = prevBlocksRef.current;
    prevBlocksRef.current = blocks;
    const threadChanged = prevThreadForFoldRef.current !== threadId;
    prevThreadForFoldRef.current = threadId;
    if (!collapsibleTurnProcess) return;
    // 换会话不是「回合结束」，不触发自动折叠分支（那属于上一条会话）。
    if (threadChanged) return;
    // 只有 `true -> false` 才需要「清除当前活跃回合的手动覆盖」：执行完毕自动收起。
    if (!(wasActive && !turnActive)) return;
    // 上一个块列表里 `isActive` 的回合（可能是本地乐观气泡、其 turnId 为空）就是
    // 刚结束的回合。清掉它残留的手动覆盖（用户执行中手动收起留下的 `false` 清掉后
    // 仍按默认的「已完结 → 收起」渲染；搜索或锚点自动展开留下的 `true` 则被收起）。
    const ended =
      prevBlocks?.filter(
        (b): b is Extract<TranscriptBlock, { kind: "turn" }> => b.kind === "turn" && b.isActive,
      ) ?? [];
    // 当前搜索命中/锚点若正落在某回合的过程项里，保留它已被自动展开的覆盖：
    // 回合结束时若一并清掉，命中所在的 `ChatItem` 会立刻卸载、当前命中标记随之消失。
    // 下标的归属按**当前**块列表（与当前 `items` 同代）判定：`prevBlocks` 的下标
    // 可能因两次渲染之间的加载前置/重放而失效。
    const endedKeys = new Set(ended.map((b) => b.groupKey));
    const protectedTargets = new Set<string>();
    for (const targetId of [activeHit?.itemId, anchor?.itemId]) {
      if (!targetId) continue;
      const index = items.findIndex((it) => it.id === targetId);
      if (index === -1) continue;
      for (const b of blocks ?? []) {
        if (b.kind !== "turn") continue;
        if (endedKeys.has(b.groupKey) && b.processIndices.includes(index)) {
          protectedTargets.add(b.groupKey);
        }
      }
    }
    const endedToClear = ended.filter((b) => !protectedTargets.has(b.groupKey));
    if (endedToClear.length > 0) {
      setOverrideState((prev) => {
        const next = prev.owner === threadId ? new Map(prev.overrides) : new Map<string, boolean>();
        let changed = false;
        for (const b of endedToClear) {
          if (next.delete(b.groupKey)) changed = true;
        }
        if (!changed) return prev;
        return { owner: threadId, overrides: next };
      });
    }
    // 回合结束内容高度骤降：贴底时保持跟随到最终报告，再由布局 effect 校正 spacer。
    // 用 layout effect 而非 passive effect：覆盖表清除与贴底必须在绘制前落定，
    // 否则会先闪一帧「展开的旧回合」，下一帧才收起。
    followIfAtBottom();
    planLayout();
    // `items.length`：回合结束的同一提交里可能又追加了尾项，需要最新的下标。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    turnActive,
    blocks,
    collapsibleTurnProcess,
    threadId,
    followIfAtBottom,
    planLayout,
    activeHit,
    anchor,
    items.length,
  ]);

  // 当前命中若落在思考块上，把它转成 `ChatItem.searchRevealKey` 的载荷：`ReasoningBlock`
  // 收到新键就在同一次提交里同步展开并滚动到命中，后续 `useLayoutEffect` 才有 `<mark>`
  // 可对位。`items.length` 而非 `items`：数组原地变更，身份不变。
  const activeReasoningReveal = useMemo<ActiveReasoningReveal>(() => {
    if (!activeHit) return null;
    const target = items.find((it) => it.id === activeHit.itemId);
    if (!target || (target.type !== "reasoning" && target.type !== "thinking")) {
      return null;
    }
    return {
      itemId: activeHit.itemId,
      // key 里带 `query`：换关键词后新命中可能落在同一 `(itemId, offset)`（例如都从
      // offset 0 起），不带 query 会漏掉这次重新展开。
      key: `${threadId ?? ""}:${query}:${activeHit.itemId}:${activeHit.offset}`,
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeHit, items.length, threadId, query]);

  // 搜索命中 / 锚点恢复落在某折叠回合的 `processIndices` 内：自动展开该回合。
  // 只展开「当前折叠」的回合；展开判断与渲染公式一致（manualOverrides 优先，
  // 默认取块的 isActive）。
  //
  // 回调经 ref 读取最新的 blocks/items/overrides，调用点（effect）只按「目标变了 /
  // 内容到了」触发，不把回调身份放进依赖——否则用户手动收起后，任何一次渲染
  // （override 变化）都会再次触发自动展开，收起永远生效不了。
  const foldDataRef = useRef<{
    blocks: TranscriptBlock[] | null;
    items: (Item | NoticeItem | ReasoningItem)[];
    overrides: ReadonlyMap<string, boolean>;
  }>({ blocks: null, items: [], overrides: EMPTY_FOLD_OVERRIDES });
  foldDataRef.current = { blocks, items, overrides: manualOverrides };

  const expandGroupForItem = useCallback(
    (itemId: string | null | undefined) => {
      if (!collapsibleTurnProcess || !itemId) return;
      const { blocks: currentBlocks, items: currentItems, overrides } = foldDataRef.current;
      if (!currentBlocks) return;
      const index = currentItems.findIndex((it) => it.id === itemId);
      if (index === -1) return;
      for (const block of currentBlocks) {
        if (block.kind !== "turn") continue;
        if (!block.processIndices.includes(index)) continue;
        const current = overrides.get(block.groupKey) ?? block.isActive;
        if (!current) setFoldExpanded(block.groupKey, true);
        return;
      }
    },
    [collapsibleTurnProcess, setFoldExpanded],
  );

  // `activeHit` 指向折叠回合内的过程项 → 展开（每个命中只主动展开一次，用户随后
  // 手动收起不会被再次顶开；切到下一个命中 offset 时才重新判定）。
  const activeHitRevealedRef = useRef<string | null>(null);
  useEffect(() => {
    if (!collapsibleTurnProcess) return;
    if (!activeHit) {
      activeHitRevealedRef.current = null;
      return;
    }
    const key = `${threadId ?? ""}:${activeHit.itemId}:${activeHit.offset}`;
    if (activeHitRevealedRef.current === key) return;
    // 目标还没到（分帧/冷启动）：不锁定，等内容到了再试。
    if (!items.some((it) => it.id === activeHit.itemId)) return;
    activeHitRevealedRef.current = key;
    expandGroupForItem(activeHit.itemId);
    // `items.length`：内容后到时要重试；不依赖 `items` 引用（原地变更）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [collapsibleTurnProcess, activeHit, items.length, threadId, expandGroupForItem]);

  // `anchor` 落在折叠回合内的过程项 → 展开（每条会话的锚点只主动展开一次）。
  // key 里带 `threadId`，换会话天然换 key，无需额外的重置 effect（重置 effect 会在
  // 挂载时晚于本 effect 运行，把刚记下的 key 抹掉，导致下一次渲染又展开一遍）。
  const anchorRevealedRef = useRef<string | null>(null);
  useEffect(() => {
    if (!collapsibleTurnProcess) return;
    if (!anchor) {
      anchorRevealedRef.current = null;
      return;
    }
    const key = `${threadId ?? ""}:${anchor.itemId}`;
    if (anchorRevealedRef.current === key) return;
    // 锚点还没到（冷会话分帧回放）：不锁定，等内容到了再试。
    if (!items.some((it) => it.id === anchor.itemId)) return;
    anchorRevealedRef.current = key;
    expandGroupForItem(anchor.itemId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [collapsibleTurnProcess, anchor, items.length, threadId, expandGroupForItem]);

  /**
   * 宿主（搜索跳转）请求开窗的**目标条号**，开到位后要一次性把视口移过去。
   *
   * 只开窗不够：窗口化之后目标那一段原本没挂载，视口多半正落在未挂载的 spacer
   * 里。窗口换到目标附近时两个 spacer 一长一短，`scrollHeight` 几乎不变、浏览器
   * 也不会自己纠正 `scrollTop`，于是**开完窗仍然什么都看不到**——用户点「下一个
   * 命中」却以为没找到。所以开到位后必须显式把那条对到视口顶。
   *
   * 位置仍然只由协调器写（`requestRestore` → `planLayout`），不新增第二条写入路径。
   */
  const pendingJumpRef = useRef<{ rawIndex: number; before: number; after: number } | null>(null);
  // hostApi 的身份必须稳定（见下），闭包里不能直接捕获渲染期的 `win`/`items`
  // ——那会让每次渲染都必须重建 hostApi。用 ref 在读的那一刻取最新值。
  const winRef = useRef(win);
  winRef.current = win;
  const itemsRef = useRef(items);
  itemsRef.current = items;

  // 宿主拿到的必须是**稳定**对象：它在事件处理器里调用 `requestFocus`，
  // 每次渲染换新引用会让调用方每次都得重取。
  //
  // `requestFocus` 在这里被包一层：
  // 1. 跳转意味着用户主动离开贴底跟随去看目标位置，必须先 `releaseFollow()`，
  //    否则后续流式增量仍会把视口拽回底部；
  // 2. 目标条号**已在当前挂载窗口内**且节点已挂载时，`windowApi.requestFocus`
  //    算出的窗口区间不变，消费 `pendingJumpRef` 的 effect 不会重跑——必须当场
  //    `requestRestore` + `planLayout` 对位，否则用户点了没有任何滚动反应；
  // 3. 目标未挂载时仍交给 hook 开窗，由下面的 effect 在挂载后对位。
  //
  // **外部协议不变**：入参 `f.index` 始终是原始 `items` 下标；折叠模式下经
  // `projectionRef.current.rawToVisible` 映射到窗口坐标系（可见下标）。目标若正落
  // 在已折叠的过程项内（`visIndex === -1`），先记下 pending 并自动展开该回合，
  // 等投影更新后由下面的 effect 继续开窗对位。
  // 位置写入仍然只走 `requestRestore` → `planLayout`，不新增第二条写入路径。
  const hostApi = useMemo<TranscriptWindowApi>(
    () => ({
      ...windowApi,
      requestFocus: (f) => {
        releaseFollow();
        const curWin = winRef.current;
        const target = itemsRef.current[f.index];
        const proj = projectionRef.current;
        const visIndex = proj ? (proj.rawToVisible[f.index] ?? -1) : f.index;
        if (visIndex < 0) {
          pendingJumpRef.current = { rawIndex: f.index, before: f.before, after: f.after };
          expandGroupForItem(target?.id);
          return;
        }
        const inWindow = visIndex >= curWin.start && visIndex < curWin.end;
        if (inWindow && target?.id && findMountedItem(elRef.current, target.id) !== null) {
          pendingJumpRef.current = null;
          requestRestore({ itemId: target.id, offset: FOCUS_JUMP_OFFSET_PX }, { clamp: true });
          planLayout();
          return;
        }
        pendingJumpRef.current = { rawIndex: f.index, before: f.before, after: f.after };
        windowApi.requestFocus({ ...f, index: visIndex });
      },
    }),
    [windowApi, releaseFollow, requestRestore, planLayout, expandGroupForItem],
  );
  useLayoutEffect(() => {
    if (!windowApiRef) return;
    windowApiRef.current = hostApi;
    return () => {
      windowApiRef.current = null;
    };
  }, [windowApiRef, hostApi]);

  // 目标一进挂载区就对位一次。`win.start/end` 变了才可能「刚进来」，所以用它触发；
  // 目标仍在窗口外就继续等下一次提交（收敛器会自己续推，不需要外部滚动）。
  useLayoutEffect(() => {
    const pending = pendingJumpRef.current;
    if (pending === null) return;
    const visIndex = projection ? (projection.rawToVisible[pending.rawIndex] ?? -1) : pending.rawIndex;
    if (visIndex < 0) return;
    if (visIndex < win.start || visIndex >= win.end) {
      windowApi.requestFocus({ index: visIndex, before: pending.before, after: pending.after });
      return;
    }
    const target = items[pending.rawIndex];
    if (!target?.id || elRef.current === null) return;
    // 还查不到节点说明这一帧节点尚未提交，等下一次。
    if (findMountedItem(elRef.current, target.id) === null) return;
    pendingJumpRef.current = null;
    requestRestore({ itemId: target.id, offset: FOCUS_JUMP_OFFSET_PX }, { clamp: true });
    planLayout();
    // `manualOverrides`：搜索跳转目标若落在折叠回合的过程项内，会被自动展开，
    // 节点在那次提交才挂载，需要再推进一次对位。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [win.start, win.end, items, requestRestore, planLayout, manualOverrides, projection, windowApi]);

  // 底部折叠后的视口保位：`toggleFold` 在点击底部按钮收起时记下目标，这里在
  // 折叠提交（过程区卸载）之后用协调器的单一写入路径对位一次。
  // - 原本贴底：继续贴底，避免底部出现大片空白；
  // - 原本在阅读：把该回合的用户消息对到视口上方 12px；若它已被窗口化裁出
  //   当前挂载区间，则交给 `requestFocus` 把该回合拉回挂载区再自动对位。
  useLayoutEffect(() => {
    const pending = pendingBottomCollapseRef.current;
    if (!pending) return;
    pendingBottomCollapseRef.current = null;

    if (pending.keepBottom) {
      followIfAtBottom();
      planLayout();
      return;
    }

    if (findMountedItem(elRef.current, pending.itemId) !== null) {
      requestRestore({ itemId: pending.itemId, offset: BOTTOM_COLLAPSE_OFFSET_PX }, { clamp: true });
      planLayout();
      return;
    }

    hostApi.requestFocus({
      index: pending.index,
      before: DEFAULT_LIMITS.buffer,
      after: 3 * DEFAULT_LIMITS.buffer,
    });
  }, [manualOverrides, followIfAtBottom, requestRestore, planLayout, hostApi]);

  // **向上翻页的触发点**（stage 2）。与窗口翻页那条路径职责不同：nudge 现走
  // `useTranscriptScroll` 过滤回声后的 `onUserScroll`（只把滚动交给窗口收敛器），
  // 而这里是唯一触发补拉更早历史的地方——「已到达内存数据的最头部且用户滚近顶
  // 部」→ 向宿主补拉更早一屏。两者刻意分开，不共用同一监听。
  //
  // 判据里的 `win.start === 0` 必须是**当前的**窗口起点，但监听器不该因窗口每
  // 次变动就重挂；故经由 ref 读取最新值，见下。
  const headStateRef = useRef({
    atHead: false,
    hasOlder: false,
    loadingOlder: false,
    olderError: null as string | null,
    onLoadOlder: undefined as (() => void) | undefined,
  });
  headStateRef.current = {
    atHead: win.start === 0,
    hasOlder,
    loadingOlder,
    olderError,
    onLoadOlder,
  };
  useEffect(() => {
    const el = elRef.current;
    if (!el) return;
    const maybeLoadOlder = () => {
      const s = headStateRef.current;
      // 四个前置条件缺一不可：已到最头部、确实还有更早历史、没有在途请求、
      // 没有未处理的错误（错误态交给用户点「重试」，不自动重试造成抖动）。
      if (!s.atHead || !s.hasOlder || s.loadingOlder || s.olderError !== null) return;
      if (!s.onLoadOlder) return;
      if (el.scrollTop > DEFAULT_LIMITS.bufferPx) return;
      s.onLoadOlder();
    };
    el.addEventListener("scroll", maybeLoadOlder, { passive: true });
    return () => el.removeEventListener("scroll", maybeLoadOlder);
  }, []);

  // 记录最近一次已完成视口对位的搜索命中键，避免窗口微调或流式更新把用户手动滚走的视口拽回。
  const alignedHitKeyRef = useRef<string | null>(null);

  // 给「当前命中」打标并在其落出视口安全区时经由单一写入路径滚入画面。
  //
  // 用 `useLayoutEffect` 在绘制前同步落地：
  // 1. `ReasoningBlock` 在同一次渲染中已因 `searchRevealKey` 同步展开，此刻 DOM 已有全部 `<mark>`；
  // 2. 长消息中后段命中或同一条消息内切换多个命中时，不必多等一帧即可将 `<mark>` 对进视口。
  //
  // `manualOverrides`：折叠回合被执行过程内的命中自动展开时，目标 `ChatItem` 在这一提交才
  // 挂载；窗口区间没变，只依赖它会漏掉这次打标。
  // `mark` 由 rehype 插件产出，随 query 变化被整体替换，存在 state 里的节点引用必然失效，
  // 所以每轮都重新找。
  useLayoutEffect(() => {
    const el = elRef.current;
    if (!el) return;
    for (const node of el.querySelectorAll<HTMLElement>("[data-search-active]")) {
      node.removeAttribute("data-search-active");
    }
    for (const node of el.querySelectorAll<HTMLElement>("[data-search-active-row]")) {
      node.removeAttribute("data-search-active-row");
    }
    if (!activeHit) {
      alignedHitKeyRef.current = null;
      return;
    }

    const row = findMountedItem(el, activeHit.itemId);
    if (!row) return;

    const mark = resolveActiveSearchMark(row, activeHit.offset, SEARCH_HIT_SELECTOR);
    if (mark) {
      mark.setAttribute("data-search-active", "true");
    } else {
      row.setAttribute("data-search-active-row", "true");
    }

    // 视口尚未布局（高度 <= 0）不做对位，且**不能**把它记成「已对齐」——
    // 否则布局落定后不会再重试。打标已在上方完成，这里直接早退。
    const viewportRect = el.getBoundingClientRect();
    const viewportHeight = el.clientHeight || viewportRect.height;
    if (viewportHeight <= 0) return;

    // key 里带 `query`：换关键词后新命中可能落在同一 `(itemId, offset)`，
    // 不带 query 会误判成「已对齐」而跳过视口定位。
    const hitKey = `${threadId ?? ""}:${query}:${activeHit.itemId}:${activeHit.offset}`;
    if (alignedHitKeyRef.current === hitKey) return;
    alignedHitKeyRef.current = hitKey;

    if (mark) {
      const rowRect = row.getBoundingClientRect();
      const markRect = mark.getBoundingClientRect();
      const offset = computeMarkRestoreOffset({
        markTop: markRect.top,
        markBottom: markRect.bottom,
        rowTop: rowRect.top,
        viewportTop: viewportRect.top,
        viewportHeight,
      });
      if (offset !== null) {
        releaseFollow();
        requestRestore({ itemId: activeHit.itemId, offset }, { clamp: true });
        planLayout();
      }
      return;
    }

    // 无 `<mark>` 兜底（如 redacted 思考块或仅匹配 Markdown 语法字符）：若行顶不在视口内，对到行顶。
    const rowRelTop = row.getBoundingClientRect().top - viewportRect.top;
    if (rowRelTop < 0 || rowRelTop > viewportHeight - FOCUS_JUMP_OFFSET_PX) {
      releaseFollow();
      requestRestore({ itemId: activeHit.itemId, offset: FOCUS_JUMP_OFFSET_PX }, { clamp: true });
      planLayout();
    }
  }, [
    activeHit,
    query,
    win.start,
    win.end,
    manualOverrides,
    threadId,
    releaseFollow,
    requestRestore,
    planLayout,
  ]);

  // 窗口变化会改变内容高度，而 WKWebView **不实现 scroll anchoring**：视口上方多挂
  // 200 条，用户看到的内容就整体位移；从下方卸载则让 `scrollHeight` 变小、
  // `scrollTop` 被浏览器往下夹，`useStickToBottom` 会把这次位移读成「用户上翻」并
  // 永久关闭跟随。所以每次窗口变更都要补偿一次。
  // **每次布局提交只允许一个位置写入者。** 旧实现有五个独立写入者（贴底、
  // 整体高度差补偿、锚点恢复、漂移校正、窗口 focus）互相覆盖：补偿把
  // `scrollHeight` 差全部当成「上方新增」，锚点下方长高时就把读者推走。
  // 现在统一交给 `TranscriptScrollCoordinator`：它按「pending 恢复 > 阅读锚点 >
  // 贴底」排序，一次布局最多写一次 `scrollTop`。
  //
  // 依赖里**没有** `win.start`/`win.end`：中位数收敛、图片迟到、窗口 trim 都会
  // 改变几何，只在窗口区间变化时维护上一份几何，会把首次收敛的高度差一路攒到
  // 用户下次滚动（Spec §4.4 第 3 条）。
  /**
   * 把挂载区的真实高度写回 `HeightBook`（Spec §4.4 第 2、3 条）。
   *
   * **结构性变化时要全量测量**，不能只在 `win.start/end` 变化时更新：图片迟到、
   * 首屏测量落定、工具卡展开都不改变窗口区间，只在窗口变化时记账会让首次收敛
   * 出来的中位数一直攒到用户滚动——表现就是「刚进会话高度不对，动一下才正常」。
   *
   * 但**不能因此每帧 setState**：它与「跟随贴底」的写入交错会让视口停在中间
   * （实测流式时 gap 280px 不再贴底）。所以返回「中位数是否真的变了」，只在变了
   * 时让调用方触发一次渲染；未变化时纯记账，不进入 React 更新。
   */
  const measureMountedHeights = useCallback((): number => {
    const el = elRef.current;
    if (!el) return windowBook.median();
    for (const node of el.querySelectorAll<HTMLElement>("[data-item-id]")) {
      const id = node.dataset.itemId;
      if (!id) continue;
      // 零高与非有限值由 `HeightBook.record` 拒绝入账（见其接口注释）。
      windowBook.record(id, node.getBoundingClientRect().height);
    }
    return windowBook.median();
  }, [windowBook]);

  /**
   * 尾部单条测量（O(1)）：只给挂载区最后一条 `[data-item-id]`（`LiveTail`）记高度。
   *
   * 纯文本增长（`textVersion`）只改变尾部那条的高度；其余挂载行的几何与上一次
   * 布局相同，不需要再逐条 `getBoundingClientRect()`（160 条 = 每帧 160 次强制
   * 同步布局）。结构性变化（窗口 / 条目 / 折叠 / 换会话）仍然走全量的
   * `measureMountedHeights()`。
   */
  const measureTailHeight = useCallback((): number => {
    const el = elRef.current;
    if (!el) return windowBook.median();
    const rows = el.querySelectorAll<HTMLElement>("[data-item-id]");
    const node = rows[rows.length - 1];
    if (node) {
      const id = node.dataset.itemId;
      // 零高与非有限值由 `HeightBook.record` 拒绝入账（见其接口注释）。
      if (id) windowBook.record(id, node.getBoundingClientRect().height);
    }
    return windowBook.median();
  }, [windowBook]);

  /**
   * 已渲染 spacer 所用的中位数。
   *
   * 它是**渲染输入**（spacer 高度 = 条数 × 中位数），所以必须能触发渲染；但每帧
   * 都 setState 会让「跟随贴底」的写入与这次渲染抢帧，实测流式时视口停在中间
   * （gap 280px 而不是 0）。因此：
   *   - 渲染期读 state，保证 React 重渲染时 spacer 不会回退到旧值；
   *   - 每次布局提交**直接把最新高度写进 DOM**，不等下一次渲染。
   * 布局 effect 在绘制前执行，所以即使中间有一次渲染把高度写成旧值，也会在
   * 同一帧内被纠正，用户看不到跳动。
   */
  const [spacerMedian, setSpacerMedian] = useState(() => windowBook.median());
  // 换 owner 会换一本**新的**账本，它的中位数从 fallback 重新开始；旧值留着会让
  // spacer 停在旧会话的高度估算上。只在换 owner 时走一次渲染，之后靠布局期直写。
  useLayoutEffect(() => {
    setSpacerMedian(windowBook.median());
  }, [layoutOwnerKey, windowBook]);

  // 未挂载区间的高度估算。`win.end` 是**排他**终点且含尾部那条，而
  // `HistoryWindow` 只渲染到 `stop = min(end, total - 1)`（尾部恒由 `LiveTail`
  // 渲染）。所以尾部下方未挂载的只有 `[stop, total - 1)` 这一段：
  //   - `end === total`（跟随中）-> `stop === total - 1` -> 下方为 0
  //   - `end < total`          -> `stop === end`         -> 下方 `total - 1 - end` 条
  // `heightRevision` 是本渲染的依赖：账本每次真实变化都会换一个值，spacer 据此
  // 在**同一个布局周期**里跟上新的中位数，而不是等下一次窗口移动。
  const medianH = spacerMedian;
  const spacerTop = win.start * medianH;
  const windowStop = Math.min(win.end, Math.max(windowItemCount - 1, 0));
  const bottomSpacerCount = Math.max(0, windowItemCount - 1 - windowStop);
  const spacerBottom = bottomSpacerCount * medianH;
  // 「spacer 是否真的占位」决定中位数变化要不要触发渲染（见上面记账 effect）。
  const spacerVisible = spacerTop > 0 || spacerBottom > 0;
  // 布局期直写 spacer 高度用的句柄，与上面两个数量配合。
  const spacerTopRef = useRef<HTMLDivElement | null>(null);
  const spacerBottomRef = useRef<HTMLDivElement | null>(null);

  /**
   * 上一次布局提交的**结构签名**：`threadId` + 窗口区间 + `structuralVersion` +
   * 条数 + spacer 是否占位 + 折叠模式。签名不变而只有 `textVersion` 变 ⇒ 纯文本
   * 增长，走 O(1) 尾部测量；签名变了 ⇒ 结构/窗口变化，走全量测量。
   */
  const lastLayoutStructureSigRef = useRef<string | null>(null);
  // 折叠切换（`manualOverrides` 换新引用）不一定改变 `structureSig`（例如窗口区间
  // 不变、条数不变），但挂载的 `[data-item-id]` 集合变了：必须走全量测量。
  const lastManualOverridesRef = useRef(manualOverrides);

  useLayoutEffect(() => {
    const structureSig = [
      threadId ?? "",
      win.start,
      win.end,
      structuralVersion,
      items.length,
      spacerVisible ? 1 : 0,
      collapsibleTurnProcess ? 1 : 0,
    ].join("\u0000");
    const overridesChanged = lastManualOverridesRef.current !== manualOverrides;
    lastManualOverridesRef.current = manualOverrides;
    const structureChanged = lastLayoutStructureSigRef.current !== structureSig || overridesChanged;
    lastLayoutStructureSigRef.current = structureSig;
    // 先记账、再写 spacer、最后决策：本次布局测到的真实高度就是这一帧的位置依据。
    // 顺序不能换——先 `planLayout` 会把「还没校正的 scrollHeight」当成结论。
    const measured = structureChanged ? measureMountedHeights() : measureTailHeight();
    const top = spacerTopRef.current;
    const bottom = spacerBottomRef.current;
    if (top) top.style.height = `${win.start * measured}px`;
    if (bottom) bottom.style.height = `${bottomSpacerCount * measured}px`;
    // 只在 spacer 可见（即上下真的还有未挂载区间）时才让 React 记住新中位数：
    // 跟随状态下两个 spacer 都是 0，高度与中位数无关，此刻 setState 只会凭空多
    // 一次渲染去和贴底写入抢帧。
    if (spacerVisible && measured !== spacerMedian) setSpacerMedian(measured);
    // 唯一位置决策者仍是 `planLayout`：它内部既要读几何也要维护锚点纠正/恢复，
    // 不能为省一次遍历绕开（绕开会让「上方内容长高后重新对位」失效）。
    planLayout();
    // 刻意不写依赖数组：与旧实现一致，**每次提交**都要推进一次布局（锚点上方
    // 图片迟到、工具卡展开都会改变几何却不改 props）。真正的 O(1) 优化在测量：
    // 结构签名不变（只有 textVersion 变）时只量尾部一条，不再逐行
    // `getBoundingClientRect()`。
  });

  // 采集用的元素句柄：与 `useStickToBottom` 的 ref 指向同一个 DOM 节点。
  const elRef = useRef<HTMLDivElement | null>(null);

  // 右下角「回到底部」悬浮按钮的可见性：由滚动事件与布局变化（`layoutTickRef`）
  // 共同推进，判定逻辑收在 `shouldShowScrollToBottom` 里。
  const [showScrollToBottom, setShowScrollToBottom] = useState(false);

  const syncScrollToBottomButton = useCallback(() => {
    const el = elRef.current;
    if (!el) {
      setShowScrollToBottom(false);
      return;
    }
    // 平滑回到底部动画进行中：中间那些向下的 `scroll` 事件只是动画推进，
    // 此刻视口仍可能离底 >= 1 屏，但用户刚点了按钮——必须保持隐藏，否则
    // 按钮在动画途中重新弹出（可见闪烁）。等动画收尾（`smoothTargetRef`
    // 清空、落回底部）后的下一次同步再按真实几何求值（结果仍是 false）。
    // 用户中途上滑/滚轮打断会立刻清掉平滑目标，后续同步恢复正常判定。
    if (isSmoothScrolling()) {
      setShowScrollToBottom(false);
      return;
    }
    const next = shouldShowScrollToBottom({
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
      scrollTop: el.scrollTop,
      itemCount: itemsRef.current.length,
    });
    setShowScrollToBottom(next);
  }, [isSmoothScrolling]);

  // 尺寸变化的唯一落点：仍由协调器决定写不写、写哪里。
  layoutTickRef.current = () => {
    planLayout();
    syncScrollToBottomButton();
  };

  // scroll 事件（用户滚动与程序化滚动）和换会话/条目数变化都重新求值可见性；
  // 布局变化走上面的 `layoutTickRef`，容器尺寸变化也能立刻反映。
  useEffect(() => {
    const el = elRef.current;
    if (!el) return;
    syncScrollToBottomButton();
    el.addEventListener("scroll", syncScrollToBottomButton, { passive: true });
    return () => {
      el.removeEventListener("scroll", syncScrollToBottomButton);
    };
  }, [threadId, items.length, syncScrollToBottomButton]);

  // 回调每次渲染都可能换身份（宿主内联箭头），用 ref 读最新的，避免把采集
  // effect（以及按钮回调）绑在它的身份上。
  const rememberRef = useRef(onRememberView);
  rememberRef.current = onRememberView;

  const handleScrollToBottom = useCallback(() => {
    setShowScrollToBottom(false);
    if (bottomSpacerCount > 0 && windowItemCount > 0) {
      // 尾部未挂载（超长会话）：直接把窗口拉回尾部再瞬时贴底，避免跨 spacer 空白动画。
      requestFocus({
        index: windowItemCount - 1,
        before: DEFAULT_LIMITS.buffer,
        after: 0,
      });
      scrollToBottom();
    } else {
      scrollToBottom({ smooth: true });
    }
    if (threadId) {
      rememberRef.current?.(threadId, null);
    }
  }, [bottomSpacerCount, windowItemCount, requestFocus, scrollToBottom, threadId]);
  // 采集 effect 只依赖 threadId（见下文），holdAnchor 的引用要经 ref 转达，
  // 免得把它塞进依赖后每次渲染都重建监听。
  const holdAnchorRef = useRef(holdAnchor);
  holdAnchorRef.current = holdAnchor;

  // 每条会话只恢复一次：`anchor` 之后可能因为采集而变化，重复对位会把用户
  // 正在做的滚动不断拉回去。
  //
  // **只在真的对好位之后才标记**。切到一条冷会话时，DOM 里还没有任何消息
  // （resume/readItems 尚未回包），此刻若先把 threadId 记下来，等回包后内容
  // 出现时已经"恢复过了"，于是再也补不上——表现为用户被永久留在底部。
  const restoredFor = useRef<string | null | undefined>(undefined);
  /** 已恢复到的位置；漂移校正据此把这一行维持在它当初的偏移上。 */
  const heldAnchor = useRef<ViewAnchor | null>(null);
  /** 已在数据层找到 index、等 `requestFocus` 开的那一窗渲染落地的锚点。 */
  const pendingAnchorRef = useRef<ViewAnchor | null>(null);
  useLayoutEffect(() => {
    // 恢复状态属于本次访问，而不是上一次成功恢复的会话。
    // A→尚未恢复的 B→A 同样必须重新对位，不能被旧 restoredFor 短路。
    restoredFor.current = undefined;
    heldAnchor.current = null;
    pendingAnchorRef.current = null;
  }, [threadId]);
  useLayoutEffect(() => {
    if (restoredFor.current === threadId) return;
    // `null` = 离开时贴底，`undefined` = 从没记过：两者都走既有的"到底"，
    // 由下面的跟随分支负责，这里不重复做。
    if (anchor == null) {
      restoredFor.current = threadId;
      return;
    }

    // 第一步：在**数据层**找 index。不能按 DOM 找——窗口化后锚点通常不在挂载区，
    // 按 DOM 找不到会被误判成「锚点真的没了」而静默跳到底部，这正是要消除的退化。
    const rawIndex = items.findIndex((it) => it.id === anchor.itemId);
    if (rawIndex === -1) {
      // 内容还在补齐：回放分帧到达，此刻可能只收到了前几帧（不含锚点那条）。
      // 不锁定，等内容继续到达再试。
      if (syncing || items.length === 0) return;
      // 已有完整内容却没有这条消息（被删/历史被截断）：回退到底部，别停在
      // 无意义的像素上，并就此锁定——再等也不会出现。
      restoredFor.current = threadId;
      scrollToBottom();
      return;
    }

    // 第二步：开窗把锚点包进挂载区。用 limits 表达，不写字面量。折叠模式下窗口
    // 坐标是可见下标：`rawToVisible === -1` 表示锚点落在已折叠的过程项内，此时
    // 先等 `anchorRevealedRef` 的自动展开提交（`projection` 变化会让本 effect 重跑）。
    const visIndex = projection ? (projection.rawToVisible[rawIndex] ?? -1) : rawIndex;
    if (visIndex < 0) return;
    requestFocus({ index: visIndex, before: DEFAULT_LIMITS.buffer, after: 3 * DEFAULT_LIMITS.buffer });
    releaseFollow();
    // 第三步：**不在这里写 scrollTop**。锚点此刻还没挂载，`querySelector` 仍找
    // 不到它；等下面的「锚点已挂载」effect 在对的位置接手。
    pendingAnchorRef.current = anchor;
    // `items.length` 是"可恢复的时机"：冷会话回放是**分帧**到达的，而生产环境下
    // `anchor` 是 Map 里的同一个对象（引用恒定）。只依赖 `anchor` 会让这个 effect
    // 在内容真正出现时不再重跑，恢复永远补不上（实测停在 2424 而非 1200）。
  }, [
    threadId,
    anchor,
    items.length,
    syncing,
    scrollToBottom,
    releaseFollow,
    items,
    requestFocus,
    projection,
  ]);

  // 锚点进入挂载区之后才由协调器对位：`planLayout` 会按 pending 目标行的真实
  // 位置算写入点，内容不足以容纳原偏移时保持 pending（不标已恢复）。
  //
  // 这里**不再自己写 scrollTop**：位置写入只剩 `planLayout` 一条路径。
  // 只要窗口/内容变化就再继续推进一次；恢复完成由 `restoredFor` 记账。
  useEffect(() => {
    if (restoredFor.current === threadId) return;
    const pending = pendingAnchorRef.current;
    if (!pending) return;
    requestRestore(pending);
    planLayout();
    const el = elRef.current;
    // 已经对好位（协调器消费了 pending）就结算本次恢复，并记住这条锚点供
    // 后续「上方增高」纠正使用 —— 否则锚点上方图片迟到时视口会整体位移。
    if (el && !hasPendingRestore()) {
      restoredFor.current = threadId;
      heldAnchor.current = pending;
      pendingAnchorRef.current = null;
      // 恢复完立刻放弃跟随，否则下一条 delta 会把人拽回底部。
      releaseFollow();
    }
  }, [
    threadId,
    win.start,
    win.end,
    items.length,
    syncing,
    requestRestore,
    planLayout,
    releaseFollow,
    hasPendingRestore,
    // `manualOverrides`：锚点落在折叠回合的过程项内时会被自动展开，目标行在
    // 这次提交才挂载，需要再推进一次 `requestRestore` + `planLayout`。
    manualOverrides,
  ]);

  useEffect(() => {
    const el = elRef.current;
    if (!el) return;
    // 采集闭包固定住本次 effect 对应的会话 id（见属性注释）。
    const owner = threadId;
    let frame: number | null = null;

    const capture = () => {
      frame = null;
      const node = elRef.current;
      const report = rememberRef.current;
      // 没有选中会话时没有可归属的位置（也不会有人读它）。
      if (!node || !report || owner === null) return;
      // scroll 的采集帧可能排在 React 已提交新会话 DOM、旧 effect 尚未清理
      // 的窗口中。闭包 owner 只能标记请求归属，不能证明当前 DOM 仍属于它。
      if (node.dataset.threadId !== owner) return;
      // 空/部分回放不是用户离开时的位置，不能覆盖尚待恢复的锚点。
      if (restoredFor.current !== owner || !node.querySelector("[data-item-id]")) return;
      // 用 hook 维护的**相对**意图判断贴底，而不是重算当下的绝对 gap：
      // 采集帧在内容增长之后才跑，此刻 gap 早已超过阈值，重算会把「仍在底部」
      // 误记成「在读历史」，切走再回来就被恢复到消息锚点并放弃跟随。
      if (isFollowing()) {
        report(owner, null);
        return;
      }
      // `getBoundingClientRect().top` 是视口坐标；减去滚动偏移即"内容坐标"。
      const base = node.getBoundingClientRect().top - node.scrollTop;
      const boxes: ItemBox[] = [];
      for (const child of node.querySelectorAll<HTMLElement>("[data-item-id]")) {
        const id = child.dataset.itemId;
        if (!id) continue;
        boxes.push({ id, top: child.getBoundingClientRect().top - base });
      }
      // 一条消息都还没有（刚切过来、resume 尚未回包）：这里没有可归属的位置，
      // 上报 `null` 会被读成「用户看的是最新」，把该会话原有的记录抹掉。
      // 不报，等内容到了自然会再采集一次。
      if (boxes.length === 0) return;
      const next = findAnchor(boxes, node.scrollTop);
      report(owner, next);
      // 用户自己滚到的新位置就是新的阅读锚点：此后锚点**上方**内容长高
      // （图片迟到、工具卡展开）必须把它纠正回来，否则视口会整体位移。
      // 贴底时不持锚点——那是「跟随」而不是「阅读中某一屏」。
      if (next !== null) {
        const anchorTop = boxes.find((b) => b.id === next.itemId)?.top ?? null;
        holdAnchorRef.current?.(next, anchorTop);
      }
    };

    const onScroll = () => {
      // 一轮滚动只量一次：读 `getBoundingClientRect` 会强制布局，滚动期间每帧
      // 量 N 条消息会把长会话的滚动拖慢。
      if (frame !== null) return;
      frame = requestAnimationFrame(capture);
    };

    const flushCapture = () => {
      if (frame !== null) cancelAnimationFrame(frame);
      capture();
    };
    if (captureViewRef) captureViewRef.current = flushCapture;
    el.addEventListener("scroll", onScroll, { passive: true });
    capture();
    return () => {
      if (captureViewRef?.current === flushCapture) captureViewRef.current = null;
      el.removeEventListener("scroll", onScroll);
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [threadId, captureViewRef]);

  // 新内容 / 流式文本变化时跟随，但**只在用户仍贴底时**。用户上翻历史后，
  // 每个 delta 都强制贴底会让他在整个生成期间反复被拽回底部，根本读不到上面的内容。
  // 仅无阅读记录的首次进入、用户新发消息或新错误横幅强制到底。
  const prevThreadRef = useRef(threadId);
  const prevCountRef = useRef(items.length);
  const prevErrorRef = useRef(error ?? null);
  const didMountRef = useRef(false);
  useEffect(() => {
    // 首次挂载且无阅读记录：打开已有历史的会话落在最新内容上。不能交给
    // `followIfAtBottom`——hook 的 `scroll` 监听此时已把意图读成「不贴底」
    // （新挂载的元素 `scrollTop` 为 0）。
    const firstRun = !didMountRef.current;
    didMountRef.current = true;

    const threadChanged = prevThreadRef.current !== threadId;
    const grew = items.length > prevCountRef.current;
    // 错误横幅是一次性的「必须看到」事件，不是流式增长：保留原来的强制贴底。
    const newError = !threadChanged && !firstRun && error != null && error !== prevErrorRef.current;
    prevThreadRef.current = threadId;
    prevCountRef.current = items.length;
    prevErrorRef.current = error ?? null;

    // 刚发出的用户消息是本地乐观回声（`local-*` id）。它出现在末尾说明是用户
    // 自己按了发送——这条新内容理应可见。
    //
    // `/compact` 的结果卡（`kind: "compact"`）同理：用户主动敲了命令，卡片就是
    // 那条命令的回执。但它的 `type` 是 `notice` 而非 `userMessage`，只看
    // `userMessage` 会让压缩期间停在原位的用户看不到新插进来的卡片。
    const newest = items[items.length - 1];
    const sentByUser =
      !threadChanged && !firstRun &&
      grew &&
      ((newest?.type === "userMessage" &&
        typeof newest.id === "string" &&
        newest.id.startsWith("local-")) ||
        (newest?.type === "notice" && newest.body?.kind === "compact"));

    // 恢复锚点的会话不在这里动视口：`useLayoutEffect` 已经对好位，再调
    // `scrollToBottom` 会把它顶掉。
    const restoring = anchor != null && (firstRun || threadChanged || restoredFor.current !== threadId);
    if (restoring) return;
    if (firstRun || sentByUser || newError) scrollToBottom();
    else if (threadChanged) scrollToBottom();
    else followIfAtBottom();
  }, [
    items.length,
    lastText,
    textVersion,
    error,
    threadId,
    anchor,
    syncing,
    scrollToBottom,
    followIfAtBottom,
    // spacer 的中位数一变，`scrollHeight` 就在**这次提交**里变了：内容变高而
    // 视口没动，等于把贴底位置甩到下面（实测流式时 gap 280px）。跟随必须跟着
    // 这次高度变化再跑一遍，否则「内容增长」与「高度校正」成为两个互不相干的
    // 渲染周期，后者会把前者的贴底成果冲掉。
    spacerMedian,
  ]);

  // ── 文本引用（划词气泡 / 高亮层 / 评论浮层 / 定位强调） ──────────────────
  const [selectionPopover, setSelectionPopover] = useState<{
    anchorRect: { top: number; bottom: number; left: number; width: number; height: number };
    quote: PendingSideQuote & { textOffset: number; prefix?: string; suffix?: string };
  } | null>(null);
  // 会话切换 / 关闭时收起选区气泡，避免把上一条会话的选区带来。
  useEffect(() => {
    setSelectionPopover(null);
  }, [threadId]);

  const [highlightRects, setHighlightRects] = useState<
    { quoteId: string; rects: RelativeRect[]; active: boolean }[]
  >([]);
  const [transientHighlight, setTransientHighlight] = useState<{
    itemId: string;
    quote: { text: string; prefix?: string; suffix?: string; textOffset?: number };
  } | null>(null);

  // `flash` 强调 2000ms 后自动恢复。
  useEffect(() => {
    if (transientHighlight === null) return;
    const timer = window.setTimeout(() => setTransientHighlight(null), 2000);
    return () => window.clearTimeout(timer);
  }, [transientHighlight]);

  // 点击用户消息里的引用卡片 / 宿主 flash 请求 → 短暂强调原文（2000ms）。
  // 通过 ref 读最新的 `items`/`hostApi`，保持回调身份稳定（ChatItem 的 memo 比较该回调）。
  const scrollToQuoteItemRef = useRef<(itemId: string) => void>(() => {});
  scrollToQuoteItemRef.current = (itemId: string) => {
    const idx = items.findIndex((it) => it.id === itemId);
    if (idx === -1) return;
    // 统一走 hostApi.requestFocus：它先 releaseFollow（否则流式 delta 会把视口
    // 拽回底部），已在窗口内则 requestRestore + planLayout，否则开窗后对位。
    hostApi.requestFocus({
      index: idx,
      before: DEFAULT_LIMITS.buffer,
      after: 3 * DEFAULT_LIMITS.buffer,
    });
  };
  const handleQuoteSelect = useCallback((q: TextQuote) => {
    setTransientHighlight({
      itemId: q.itemId,
      quote: {
        text: q.text,
        prefix: q.prefix ?? undefined,
        suffix: q.suffix ?? undefined,
      },
    });
    scrollToQuoteItemRef.current(q.itemId);
  }, []);

  // `edit` 模式的定位请求：打开该引用的评论浮层（与 pendingQuotes+activeQuoteId 并行）。
  const [editFocus, setEditFocus] = useState<{
    itemId: string;
    quote: { text: string; prefix?: string; suffix?: string; textOffset?: number };
    quoteId?: string;
  } | null>(null);

  // 处理宿主 `quoteFocusRequest`（按 seq 去重）。
  const handledFocusSeq = useRef<number | null>(null);
  useEffect(() => {
    if (quoteFocusRequest === null) {
      handledFocusSeq.current = null;
      return;
    }
    if (handledFocusSeq.current === quoteFocusRequest.seq) return;
    handledFocusSeq.current = quoteFocusRequest.seq;
    const { itemId, quote, mode, quoteId } = quoteFocusRequest;
    if (mode === "edit") {
      setEditFocus({ itemId, quote, quoteId });
      setTransientHighlight(null);
    } else {
      setEditFocus(null);
      setTransientHighlight({ itemId, quote });
    }
    scrollToQuoteItemRef.current(itemId);
  }, [quoteFocusRequest]);

  // 切换会话时清掉上一个会话的编辑/强调态（否则浮层与高亮会残留到新会话）。
  useEffect(() => {
    setEditFocus(null);
    setTransientHighlight(null);
  }, [threadId]);

  // 被编辑的引用已从 pendingQuotes 消失（芯片 `×` 移除或已发送）时，收起编辑态；
  // 否则 editFocus 分支会继续为一条不存在的引用渲染高亮与评论浮层。
  useEffect(() => {
    if (editFocus === null || editFocus.quoteId === undefined) return;
    if (pendingQuotes.some((q) => q.id === editFocus.quoteId)) return;
    setEditFocus(null);
  }, [pendingQuotes, editFocus]);

  // 撤销 `edit` 模式的临时浮层：关闭时清掉。
  const closeEditFocus = useCallback(() => {
    setEditFocus(null);
    onCloseQuoteComment?.();
  }, [onCloseQuoteComment]);

  // 计算高亮矩形：所有 pendingQuotes + 当前 transientHighlight。
  // `structuralVersion`/`textVersion`/窗口边界变化都要重算；再把 ResizeObserver 挂在
  // content 层，布局变化（字号、展开工具卡）时重算。
  useLayoutEffect(() => {
    const scrollerEl = elRef.current;
    if (!scrollerEl) return;
    const contentEl = scrollerEl.querySelector<HTMLElement>("[data-transcript-content]");
    if (!contentEl) return;

    const compute = () => {
      const next: { quoteId: string; rects: RelativeRect[]; active: boolean }[] = [];
      // 正在编辑的引用若同时是待发引用，它就是激活态（避免出现两个同名高亮）。
      for (const q of pendingQuotes) {
        const itemEl = findMountedItem(scrollerEl, q.itemId);
        if (!itemEl) continue;
        const range = resolveQuoteRange(itemEl, {
          text: q.text,
          prefix: q.prefix,
          suffix: q.suffix,
          textOffset: q.textOffset,
        });
        if (!range) continue;
        const rects = computeRelativeRects(range, contentEl);
        if (rects.length === 0) continue;
        const active = q.id === activeQuoteId || (editFocus !== null && editFocus.quoteId === q.id);
        next.push({ quoteId: q.id, rects, active });
      }
      if (
        editFocus !== null &&
        !pendingQuotes.some((q) => editFocus.quoteId !== undefined && q.id === editFocus.quoteId)
      ) {
        const itemEl = findMountedItem(scrollerEl, editFocus.itemId);
        if (itemEl) {
          const range = resolveQuoteRange(itemEl, editFocus.quote);
          if (range) {
            const rects = computeRelativeRects(range, contentEl);
            if (rects.length > 0) {
              next.push({ quoteId: editFocus.quoteId ?? "__edit__", rects, active: true });
            }
          }
        }
      }
      if (transientHighlight !== null) {
        const itemEl = findMountedItem(scrollerEl, transientHighlight.itemId);
        if (itemEl) {
          const range = resolveQuoteRange(itemEl, transientHighlight.quote);
          if (range) {
            const rects = computeRelativeRects(range, contentEl);
            if (rects.length > 0) {
              next.push({ quoteId: "__transient__", rects, active: true });
            }
          }
        }
      }
      setHighlightRects((prev) => {
        if (prev.length === next.length) {
          let same = true;
          for (let i = 0; i < prev.length; i += 1) {
            if (
              prev[i].quoteId !== next[i].quoteId ||
              prev[i].active !== next[i].active ||
              prev[i].rects.length !== next[i].rects.length
            ) {
              same = false;
              break;
            }
            for (let j = 0; j < prev[i].rects.length; j += 1) {
              const a = prev[i].rects[j];
              const b = next[i].rects[j];
              if (a.left !== b.left || a.top !== b.top || a.width !== b.width || a.height !== b.height) {
                same = false;
                break;
              }
            }
            if (!same) break;
          }
          if (same) return prev;
        }
        return next;
      });
    };

    compute();
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(() => compute());
      observer.observe(contentEl);
    }
    return () => {
      observer?.disconnect();
    };
  }, [
    pendingQuotes,
    activeQuoteId,
    transientHighlight,
    editFocus,
    structuralVersion,
    textVersion,
    items.length,
    win.start,
    win.end,
    threadId,
  ]);

  // 评论浮层的视口锚点：必须用**视口坐标**（浮层是 `fixed`），且随滚动/尺寸
  // 变化重量。`highlightRects` 是相对 `[data-transcript-content]` 的坐标，若只
  // 在 render 期读 `getBoundingClientRect()`，滚动后不会重渲染，浮层会停在旧位置。
  const viewportFallbackAnchor = () => ({
    left: typeof window === "undefined" ? 0 : window.innerWidth / 2 - 1,
    top: typeof window === "undefined" ? 0 : window.innerHeight - 140,
    width: 2,
    height: 2,
    bottom: typeof window === "undefined" ? 2 : window.innerHeight - 138,
  });
  const activePendingQuote =
    activeQuoteId !== null ? pendingQuotes.find((q) => q.id === activeQuoteId) ?? null : null;
  const editPendingQuote =
    editFocus !== null && editFocus.quoteId !== undefined
      ? pendingQuotes.find((q) => q.id === editFocus.quoteId) ?? null
      : null;
  const commentTarget: {
    quoteId?: string;
    itemId: string;
    excerpt: string;
    initialComment: string;
  } | null = (() => {
    if (activePendingQuote !== null) {
      return {
        quoteId: activePendingQuote.id,
        itemId: activePendingQuote.itemId,
        excerpt: activePendingQuote.text,
        initialComment: activePendingQuote.comment ?? "",
      };
    }
    if (editFocus !== null) {
      return {
        quoteId: editFocus.quoteId,
        itemId: editFocus.itemId,
        excerpt: editPendingQuote?.text ?? editFocus.quote.text,
        initialComment: editPendingQuote?.comment ?? "",
      };
    }
    return null;
  })();
  // 锚点几何在 layout effect 里量，滚动 / 窗口 / 容器尺寸变化时重算并 rAF 合并。
  // `sourceUnavailable` 只在解析不到高亮矩形时为 true（已 `/compact` 或未加载）。
  const [commentAnchorRect, setCommentAnchorRect] = useState<{
    top: number;
    bottom: number;
    left: number;
    width: number;
    height: number;
  } | null>(null);
  const [commentSourceUnavailable, setCommentSourceUnavailable] = useState(false);
  const commentKey = commentTarget?.quoteId ?? null;
  const commentItemId = commentTarget?.itemId ?? null;
  const commentActive = commentTarget !== null;
  useLayoutEffect(() => {
    if (!commentActive) {
      setCommentAnchorRect(null);
      setCommentSourceUnavailable(false);
      return;
    }
    let frame: number | null = null;
    const measure = () => {
      frame = null;
      const scrollerEl = elRef.current;
      const contentEl = scrollerEl?.querySelector<HTMLElement>("[data-transcript-content]");
      const contentRect = contentEl?.getBoundingClientRect();
      let rect: RelativeRect | undefined;
      if (activePendingQuote !== null) {
        rect = highlightRects.find((h) => h.quoteId === activePendingQuote.id)?.rects[0];
      } else if (editFocus !== null) {
        const activeId = editFocus.quoteId ?? "__edit__";
        rect = highlightRects.find((h) => h.quoteId === activeId)?.rects[0];
      }
      const next =
        rect !== undefined && contentRect !== undefined
          ? {
              left: contentRect.left + rect.left,
              top: contentRect.top + rect.top,
              width: rect.width,
              height: rect.height,
              bottom: contentRect.top + rect.top + rect.height,
            }
          : viewportFallbackAnchor();
      const unavailable = rect === undefined;
      setCommentSourceUnavailable((prev) => (prev === unavailable ? prev : unavailable));
      setCommentAnchorRect((prev) =>
        prev !== null &&
        prev.left === next.left &&
        prev.top === next.top &&
        prev.width === next.width &&
        prev.height === next.height &&
        prev.bottom === next.bottom
          ? prev
          : next,
      );
    };
    const schedule = () => {
      if (frame !== null) return;
      frame = requestAnimationFrame(measure);
    };
    const scrollerEl = elRef.current;
    measure();
    scrollerEl?.addEventListener("scroll", schedule, { passive: true });
    window.addEventListener("resize", schedule);
    let observer: ResizeObserver | null = null;
    const contentEl = scrollerEl?.querySelector<HTMLElement>("[data-transcript-content]");
    if (contentEl && typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(schedule);
      observer.observe(contentEl);
    }
    return () => {
      scrollerEl?.removeEventListener("scroll", schedule);
      window.removeEventListener("resize", schedule);
      observer?.disconnect();
      if (frame !== null) cancelAnimationFrame(frame);
    };
    // `highlightRects` 变化（窗口翻页/布局变化）与目标身份变化都要重算；
    // `commentItemId`/`commentKey` 覆盖了摘录文本变化但 id 不变的情形。
  }, [
    commentActive,
    commentKey,
    commentItemId,
    activePendingQuote,
    editFocus,
    highlightRects,
  ]);

  // 划词监听：只在启用时挂到滚动容器上。
  const handleTranscriptMouseUp = useCallback(() => {
    if (!enableTextSelection) return;
    const scrollerEl = elRef.current;
    if (!scrollerEl) return;
    const captured = captureSelectionQuote(window.getSelection(), scrollerEl);
    if (captured === null) {
      setSelectionPopover(null);
      return;
    }
    // jsdom 的 Range 未实现 `getBoundingClientRect`（真实浏览器/WKWebView 有）；
    // 缺失时退回零矩形，由气泡自带的视口钳制兜底定位。
    const r =
      typeof captured.range.getBoundingClientRect === "function"
        ? captured.range.getBoundingClientRect()
        : { top: 0, bottom: 0, left: 0, width: 0, height: 0 };
    setSelectionPopover({
      anchorRect: { top: r.top, bottom: r.bottom, left: r.left, width: r.width, height: r.height },
      quote: {
        itemId: captured.itemId,
        text: captured.text,
        textOffset: captured.textOffset,
        prefix: captured.prefix,
        suffix: captured.suffix,
      },
    });
  }, [enableTextSelection]);

  // 滚动超过 24px 时关闭选区气泡；Esc 与点击外部由 SelectionPopover 自己监听。
  useEffect(() => {
    if (selectionPopover === null) return;
    const scrollerEl = elRef.current;
    const startTop = scrollerEl?.scrollTop ?? 0;
    const onScroll = () => {
      if (scrollerEl && Math.abs(scrollerEl.scrollTop - startTop) > 24) {
        setSelectionPopover(null);
      }
    };
    scrollerEl?.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      scrollerEl?.removeEventListener("scroll", onScroll);
    };
  }, [selectionPopover]);

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={setScroller}
        data-thread-id={threadId ?? undefined}
        // 稳定的「这是转录滚动容器」标记：设计/验收脚本按它取元素（`data-thread-id`
        // 只表达归属，换会话就变，且旁支的合成 id 也不适合当选择器）。
        data-transcript-scroller=""
        // 必须保持普通块级滚动容器（不加 flex / flex-col）：macOS WKWebView 对
        // `display: flex; flex-direction: column` + `scrollbar-gutter: stable both-edges`
        // 存在布局 bug，会把内层居中正文列往左多推 17px；竖向 flex 布局已由内层 content 承担。
        className="subtle-scrollbar min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-2.5 py-3 @[520px]/main:px-4 @[520px]/main:[scrollbar-gutter:stable_both-edges]"
        onMouseUp={enableTextSelection ? handleTranscriptMouseUp : undefined}
      >
        {/* 居中限宽内容列：滚动容器本身铺满整列以保证滚动条贴右且两侧留白可滚，
            正文/占位/spacer 统一收窄到 max-w-3xl，与空会话首页和底部输入卡对齐。 */}
        <div
          data-transcript-content=""
          className="relative mx-auto flex w-full max-w-3xl flex-col pb-10"
        >
          {/* `structuralVersion` travels as a **prop**, not a `key`. `items` is the
              same array instance for the whole session, so without a changing input
              the memoized prefix would never rebuild after an in-place slot replace.
              A `key` would rebuild it by *remounting* it, which throws away the
              local state underneath — an expanded reasoning block and an open tool
              card — on every item event, and re-issues the
              prefix bubbles' image reads. The prop re-renders in place instead, and
              each `ChatItem` still memoizes, so unchanged messages stay untouched. */}
          {/* 转录为空时才谈得上「占位」。有内容一律原样，绝不遮挡用户正在读的东西。
              桌面端（`!isRemote`）永不渲染：不加任何新视觉元素（设计 §6.1）。 */}
          {items.length === 0 && isRemote && (syncing || syncError !== null) ? (
            syncError !== null ? (
              <TranscriptPlaceholder kind="failed" reason={syncError} onRetry={onRetrySync} />
            ) : (
              <TranscriptPlaceholder kind="loading" />
            )
          ) : null}
          {/* 未挂载历史的占位高度：滚动条比例因此真实，滚动仍由浏览器原生完成。
              **必须 `shrink-0`**：容器是 `flex-col`，flex 子项默认 `flex-shrink: 1`，
              而 spacer 没有内容、`min-height: auto` 也解析成 0，于是它会被压成 0 高度
              ——占位完全失效，`scrollHeight` 只剩已挂载部分，滚动条比例失真，滚到
              未挂载区间就是一片空白（真实浏览器实测：样式 53984px，实际 0px）。 */}
          {/* 更早历史的入口 / 进度 / 失败重试（stage 2）。放在头部 spacer **之前**：
              spacer 是未挂载区间的占位高度，这条状态条属于"头部之上还能再拉什么"，
              必须始终可见，不能被 spacer 推到视口外。
              `shrink-0` 与 spacer 同理：容器是 flex-col，不写会被压成 0 高。
              三个标志全假时**一个节点都不渲染**（桌面端零视觉变化）。 */}
          {(hasOlder || loadingOlder || olderError !== null) && (
            <div
              data-load-older-banner=""
              className="shrink-0 py-1 text-center text-xs"
            >
              {loadingOlder ? (
                <span className="text-fg-subtle">{t("chat.loadOlder")}</span>
              ) : olderError !== null ? (
                <span className="inline-flex items-center gap-2 text-[var(--trace-danger)]">
                  <span className="whitespace-pre-wrap break-words">{olderError}</span>
                  {onLoadOlder && (
                    <button
                      type="button"
                      onClick={onLoadOlder}
                      className="rounded-md border border-line-strong px-2 py-0.5 text-xs hover:bg-raised"
                    >
                      {t("chat.retry")}
                    </button>
                  )}
                </span>
              ) : (
                onLoadOlder && (
                  <button
                    type="button"
                    onClick={onLoadOlder}
                    className="rounded-md border border-line-strong px-2 py-0.5 text-xs hover:bg-raised"
                  >
                    {t("chat.loadOlderButton")}
                  </button>
                )
              )}
            </div>
          )}
          <div
            ref={spacerTopRef}
            data-spacer="top"
            aria-hidden="true"
            className="shrink-0"
            style={{ height: spacerTop }}
          />
          {/* `collapsibleTurnProcess === true`（主对话流默认）：按回合块渲染；
              `false`（旁支默认）时走原 `<HistoryWindow>` + `<LiveTail>`，零 DOM/零行为变更（spec §3.5.3）。 */}
          {collapsibleTurnProcess && blocks && projection ? (
            <GroupedHistoryWindow
              items={items}
              start={win.start}
              end={win.end}
              blocks={blocks}
              projection={projection}
              manualOverrides={manualOverrides}
              onToggleFold={toggleFold}
              turnTimings={turnTimings}
              threadId={threadId}
              call={effectiveCall}
              onLoadFullItem={onLoadFullItem}
              onOpenThread={onOpenThread}
              environmentLabelOf={environmentLabelOf}
              query={query}
              onRetryCompact={onRetryCompact}
              compactRetryDisabled={compactRetryDisabled}
              activeReasoningId={activeReasoningId}
              activeReasoningReveal={activeReasoningReveal}
              onQuoteSelect={handleQuoteSelect}
            />
          ) : (
            <>
              <HistoryWindow
                items={items}
                total={items.length}
                start={win.start}
                end={win.end}
                structuralVersion={structuralVersion}
                threadId={threadId}
                call={effectiveCall}
                onLoadFullItem={onLoadFullItem}
                onOpenThread={onOpenThread}
                environmentLabelOf={environmentLabelOf}
                query={query}
                onRetryCompact={onRetryCompact}
                compactRetryDisabled={compactRetryDisabled}
                activeReasoningReveal={activeReasoningReveal}
                onQuoteSelect={handleQuoteSelect}
              />
              {tail && (
                <LiveTail
                  key={tail.id ?? "tail"}
                  item={tail}
                  index={items.length - 1}
                  threadId={threadId}
                  call={effectiveCall}
                  onLoadFullItem={onLoadFullItem}
                  onOpenThread={onOpenThread}
                  environmentLabelOf={environmentLabelOf}
                  query={query}
                  onRetryCompact={onRetryCompact}
                  compactRetryDisabled={compactRetryDisabled}
                  activeReasoningId={activeReasoningId}
                  activeReasoningReveal={activeReasoningReveal}
                  onQuoteSelect={handleQuoteSelect}
                />
              )}
            </>
          )}
          <div
            ref={spacerBottomRef}
            data-spacer="bottom"
            aria-hidden="true"
            className="shrink-0"
            style={{ height: spacerBottom }}
          />
          {retrying && (
            <div className="my-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs break-words text-[var(--trace-warning)]">
              {t("chat.retrying", {
                cause: t(RETRY_CAUSE_KEYS[retrying.cause]),
                attempt: retrying.attempt,
                max: retrying.max,
              })}
            </div>
          )}
          {error && (
            <div
              role="alert"
              className="my-2 rounded-lg border border-red-500/35 bg-red-500/10 px-3 py-2 text-xs leading-relaxed text-[var(--trace-danger)] whitespace-pre-wrap break-words"
            >
              {error}
            </div>
          )}
          {/*
            引用高亮层：独立于 ReactMarkdown 的绝对定位覆盖层，只画半透明色块、
            `pointer-events-none`，绝不改 Markdown 的 DOM 结构。坐标相对 content 列。
          */}
          {highlightRects.length > 0 && (
            <div
              data-testid="quote-highlight-layer"
              aria-hidden="true"
              className="pointer-events-none absolute inset-0"
            >
              {highlightRects.map((group) =>
                group.rects.map((rect, i) => (
                  <div
                    key={`${group.quoteId}-${i}`}
                    data-testid="quote-highlight-rect"
                    data-quote-id={group.quoteId}
                    data-active={group.active ? "true" : undefined}
                    className={
                      group.active
                        ? "pointer-events-none absolute rounded-sm border-b-2 border-quote-highlight-active-border bg-quote-highlight-active-bg/60"
                        : "pointer-events-none absolute rounded-sm bg-quote-highlight-bg/45"
                    }
                    style={{
                      left: rect.left,
                      top: rect.top,
                      width: rect.width,
                      height: rect.height,
                    }}
                  />
                )),
              )}
            </div>
          )}
        </div>
        {selectionPopover !== null && (
          <SelectionPopover
            anchorRect={selectionPopover.anchorRect}
            canAskSide={canAskSide}
            onAddToChat={() => {
              const q = selectionPopover.quote;
              onAddQuote?.({
                itemId: q.itemId,
                text: q.text,
                prefix: q.prefix,
                suffix: q.suffix,
                textOffset: q.textOffset,
              });
              window.getSelection()?.removeAllRanges();
              setSelectionPopover(null);
            }}
            onAskInSideChat={() => {
              const q = selectionPopover.quote;
              onAskSideQuote?.({ itemId: q.itemId, text: q.text });
              window.getSelection()?.removeAllRanges();
              setSelectionPopover(null);
            }}
            onDismiss={() => setSelectionPopover(null)}
          />
        )}
        {commentTarget !== null && commentAnchorRect !== null && (
          <QuoteCommentPopover
            key={
              commentTarget.quoteId ??
              `${commentTarget.itemId}:${commentTarget.excerpt}`
            }
            anchorRect={commentAnchorRect}
            excerpt={commentTarget.excerpt}
            initialComment={commentTarget.initialComment}
            sourceUnavailable={commentSourceUnavailable}
            onSave={(comment) => {
              if (commentTarget.quoteId) onUpdateQuoteComment?.(commentTarget.quoteId, comment);
              closeEditFocus();
            }}
            onCancel={closeEditFocus}
            onDelete={() => {
              if (commentTarget.quoteId) onDeleteQuote?.(commentTarget.quoteId);
              closeEditFocus();
            }}
          />
        )}
      </div>
      <ScrollToBottomButton
        visible={showScrollToBottom}
        onClick={handleScrollToBottom}
      />
    </div>
  );
}
