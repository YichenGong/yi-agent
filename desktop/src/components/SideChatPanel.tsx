/**
 * 桌面端右侧并排侧边聊天面板（spec §2.5）。
 *
 * 嵌入式标签视图：由右侧工作区以标签页形式渲染（无内部顶栏、无固定宽度）。
 * 面板自包含：旁支 `ChatView` 正文、待发引用卡片与旁支输入区；标签的标题与
 * 关闭动作由宿主标签栏提供。仅在 `active` 为真时把光标交给输入框。
 *
 * 正文只读快照（`sideItemsForChat` 剥掉媒体），`enableTextSelection={false}`：
 * 侧边聊天内不提供再次划词引用。
 */
import { useEffect, useLayoutEffect, useRef, useState } from "react";

import type { SideSession } from "../hooks/useSideSession";
import {
  computeComposerTextareaMetrics,
  measureTextareaMinHeight,
} from "../lib/composerHeight";
import { useI18n } from "../lib/i18n";
import { formatSideQuoteMessage } from "../lib/quoteFormat";
import { sideItemsForChat } from "../lib/sideItems";
import { sideInputPolicy, type SideCommand } from "../lib/sideCommands";
import type { PendingSideQuote } from "../lib/textQuoteAnchor";
import { isImeEnter, useImeGuard } from "../lib/imeEnter";
import { ChatView } from "./ChatView";
import { SessionErrorBanner } from "./SessionErrorBanner";

/** 两条待发引用是否指向同一段原文（宿主每次渲染重建对象也要按内容比较）。 */
function sameQuote(a: PendingSideQuote | null, b: PendingSideQuote | null): boolean {
  if (a === b) return true;
  if (a === null || b === null) return false;
  return a.itemId === b.itemId && a.text === b.text;
}

export interface SideChatPanelProps {
  /** 当前旁支会话；`null` 表示 `side/open` 尚在途（`phase === "opening"`）。 */
  side: SideSession | null;
  phase: "idle" | "opening" | "open";
  /** 是否为当前激活的标签页；非激活时不抢占输入框焦点。默认 `true`。 */
  active?: boolean;
  /** 打开阶段的失败原因（还没建成旁支会话时由 hook 记下）。 */
  openError?: string | null;
  /** 旁支中性提示（例如 `/usage` 输出）。 */
  notice?: string | null;
  /** 划词「在侧边聊天中提问」留下的待发引用卡片。 */
  pendingSideQuote: PendingSideQuote | null;
  /** 同一引用重复发起时递增，驱动输入框重新聚焦。 */
  quoteRevision?: number;
  onClearQuote: () => void;
  /**
   * 提交一轮旁支消息（带待发引用时 `text` 是格式化后的 `> 引用\n\n问题`）。
   *
   * 第二个参数是输入框里的**原始问题**：hook 失败恢复草稿时写回它，不能把
   * `> 引用\n\n问题` 灌回输入框造成重复引用。草稿清空/恢复也由 hook 按该快照
   * 判断，只有提交期间用户没改动草稿时才动作。
   */
  onSubmit: (text: string, rawDraft?: string) => Promise<unknown> | unknown;
  /**
   * 旁支作用域命令（`/back`、`/side-close`、`/help`、`/config`、`/usage`）。
   *
   * 面板里的输入与主输入走**同一条** `sideInputPolicy`：旁支命令绝不能溜回
   * 父会话的 slash，否则 `/usage` 会显示父的用量、`/clear` 会清掉父的上下文。
   * 返回 `false` 表示未受理，输入保持原样。
   */
  onSideCommand?: ((command: SideCommand) => Promise<boolean> | boolean) | null;
  /** 该宿主是否声明了 `side_conversation_v2`。 */
  supported?: boolean;
  /** 本设备能不能下发 Control 类操作（Observe 只能看）。 */
  canControl?: boolean;
  onStop: () => void | Promise<void>;
  onDismissError?: () => void;
  draft: string;
  onDraftChange: (text: string) => void;
  structuralVersion?: number;
  isRemote?: boolean;
}

export function SideChatPanel({
  side,
  phase,
  active = true,
  openError = null,
  notice = null,
  pendingSideQuote,
  quoteRevision = 0,
  onClearQuote,
  onSubmit,
  onSideCommand = null,
  supported = true,
  canControl = true,
  onStop,
  onDismissError,
  draft,
  onDraftChange,
  structuralVersion = 0,
  isRemote = false,
}: SideChatPanelProps) {
  const { t } = useI18n();
  const [text, setText] = useState(draft);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const ime = useImeGuard();
  const submittingRef = useRef(false);
  /** 最新文本的镜像：等待命令/发送回包期间用户继续编辑时不覆盖新内容。 */
  const latestTextRef = useRef(text);
  latestTextRef.current = text;
  /** 最新待发引用的镜像：在途提交 resolve 时据此判断引用是否已被换掉。 */
  const latestQuoteRef = useRef(pendingSideQuote);
  latestQuoteRef.current = pendingSideQuote;
  /** 最新引用版本号的镜像：同一段原文被重新发起也算换了引用。 */
  const latestQuoteRevisionRef = useRef(quoteRevision);
  latestQuoteRevisionRef.current = quoteRevision;

  // 草稿由宿主按旁支会话保存（切走/切回都在）：外部值变化或换代时同步回本地。
  useEffect(() => {
    setText(draft);
  }, [draft, side?.sideId]);

  // 标签激活、切换到另一条旁支、或收到新的待发引用时把光标交给输入框。
  useEffect(() => {
    if (!active) return;
    inputRef.current?.focus();
  }, [active, side?.sideId, pendingSideQuote, quoteRevision]);

  const lastWidthRef = useRef<number>(0);
  const syncTextareaHeight = () => {
    const el = inputRef.current;
    if (!el) return;
    const prevScrollTop = el.scrollTop;
    el.style.height = "auto";
    const minHeight = measureTextareaMinHeight(el, 3);
    const viewportHeight = typeof window !== "undefined" ? window.innerHeight : 0;
    const metrics = computeComposerTextareaMetrics({
      scrollHeight: el.scrollHeight,
      minHeight,
      variant: "chat",
      isMobile: false,
      viewportHeight,
    });
    el.style.height = metrics.heightPx === null ? "" : `${metrics.heightPx}px`;
    el.style.overflowY = metrics.overflowY;
    if (metrics.overflowY === "auto") {
      el.scrollTop = prevScrollTop;
    }
  };
  const syncTextareaHeightRef = useRef(syncTextareaHeight);
  syncTextareaHeightRef.current = syncTextareaHeight;

  useLayoutEffect(() => {
    syncTextareaHeight();
  }, [text, active, side?.sideId]);

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    lastWidthRef.current = el.clientWidth;
    const handleWindowResize = () => syncTextareaHeightRef.current();
    window.addEventListener("resize", handleWindowResize);

    if (typeof ResizeObserver === "undefined") {
      return () => window.removeEventListener("resize", handleWindowResize);
    }
    const observer = new ResizeObserver(() => {
      const width = el.clientWidth;
      if (Math.abs(width - lastWidthRef.current) > 0.5) {
        lastWidthRef.current = width;
        syncTextareaHeightRef.current();
      }
    });
    observer.observe(el);
    return () => {
      window.removeEventListener("resize", handleWindowResize);
      observer.disconnect();
    };
  }, []);

  const running = side?.running ?? false;
  const stopping = side?.stopping ?? false;
  const opening = side === null || phase === "opening";
  const errorMessage =
    side?.error !== null && side?.error !== undefined
      ? side.error.message || side.error.reason || t("app.side.turnFailed")
      : (openError ?? null);
  const items = side !== null ? sideItemsForChat(side.items) : [];
  const hasQuote = pendingSideQuote !== null;
  // 面板里的输入始终属于旁支（`view: "side"`），与主输入共用同一条策略：
  // 命令优先于发送、旁支里只允许状态类命令、带引用时拒绝命令。
  const policy = sideInputPolicy({
    platform: "desktop",
    view: "side",
    running,
    attachmentCount: hasQuote ? 1 : 0,
    text,
    supported,
    canControl,
  });
  const canSend =
    !opening &&
    !running &&
    (hasQuote || text.trim().length > 0) &&
    (policy.action === "sendSide" || policy.action === "executeSideCommand");
  const blockedReason =
    policy.action === "blocked" ? (policy.reason ?? null) : null;

  /** 执行一条旁支命令；受理后清掉**这次提交的命令文本**（与主输入同规则）。 */
  const runCommand = async (command: SideCommand) => {
    const submitted = text;
    const accepted = await (onSideCommand?.(command) ?? false);
    if (accepted && latestTextRef.current === submitted) {
      setText("");
      onDraftChange("");
    }
  };

  const handleSubmit = async () => {
    if (submittingRef.current) return;
    const question = text;
    if (policy.action === "blocked" || policy.action === "stop") return;
    if (policy.action === "executeSideCommand" && policy.command) {
      // 命令永远不能因为用户敲了 Enter 或点了按钮就漏给模型。
      await runCommand(policy.command);
      return;
    }
    if (!hasQuote && question.trim() === "") return;
    // 快照这次提交的引用（含版本号）：在途期间用户可能从主会话重新划词并
    // 「在侧边聊天中提问」换上一张新引用卡片（甚至同一段原文重新发起，版本号
    // 会变）；旧提交 resolve 时不能把新引用清掉。
    const submittedQuote = pendingSideQuote;
    const submittedRevision = quoteRevision;
    const payload =
      submittedQuote !== null
        ? formatSideQuoteMessage(submittedQuote, question)
        : question;
    submittingRef.current = true;
    try {
      // 传原始问题作为第二个参数：失败恢复草稿时用原文，不用带引用的格式化 payload。
      const result = await onSubmit(payload, question);
      // `false` = 服务端未受理（如运行中/断连/失败）：保留引用卡片并恢复输入文本。
      if (result === false) {
        if (latestTextRef.current === question) {
          setText(question);
          onDraftChange(question);
        }
        return;
      }
      // 受理成功：仅当这次提交的文本还在输入框里时才清稿，不覆盖在途新编辑。
      if (latestTextRef.current === question) {
        setText("");
        onDraftChange("");
      }
      // 引用同理：只有当前待发引用仍是这次提交的那条（内容与版本号都未变）时才
      // 清掉；宿主每次渲染重建同值对象不算换了引用，换了新引用（或同一段原文重新
      // 发起）则保留。
      if (
        submittedQuote !== null &&
        sameQuote(latestQuoteRef.current, submittedQuote) &&
        latestQuoteRevisionRef.current === submittedRevision
      ) {
        onClearQuote();
      }
    } catch {
      if (latestTextRef.current === question) {
        setText(question);
        onDraftChange(question);
      }
    } finally {
      submittingRef.current = false;
    }
  };

  const handleDraftChange = (next: string) => {
    setText(next);
    onDraftChange(next);
  };

  return (
    <div
      data-testid="side-chat-panel"
      aria-label={t("chat.quote.sideTitle")}
      className="flex min-h-0 flex-1 flex-col bg-surface"
    >
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
        <ChatView
          items={items}
          error={null}
          retrying={null}
          threadId={side !== null ? `side:${side.sideId}` : null}
          structuralVersion={structuralVersion}
          query=""
          syncing={false}
          syncError={null}
          isRemote={isRemote}
          enableTextSelection={false}
        />
      </div>

      <div className="shrink-0 border-t border-line px-3 pb-3 pt-2">
        <SessionErrorBanner
          message={errorMessage}
          onDismiss={onDismissError}
        />
        {notice !== null && notice.trim() !== "" && (
          <p role="status" className="p-2 text-xs text-fg-muted">
            {notice}
          </p>
        )}
        {blockedReason !== null && (
          <p role="status" className="mb-2 px-1 text-xs text-amber-600">
            {blockedReason}
          </p>
        )}
        {pendingSideQuote !== null && (
          <div
            data-testid="side-quote-card"
            className="mb-2 flex items-start gap-2 rounded-xl border border-line bg-quote-highlight-bg/70 px-2.5 py-2 text-xs text-fg"
          >
            <div className="min-w-0 flex-1">
              <div className="mb-0.5 text-[11px] font-medium text-fg-subtle">
                {t("chat.quote.sideQuoteLabel")}
              </div>
              <div className="max-h-24 overflow-y-auto whitespace-pre-wrap break-words">
                {pendingSideQuote.text}
              </div>
            </div>
            <button
              type="button"
              aria-label={t("chat.quote.removeSideQuote")}
              title={t("chat.quote.removeSideQuote")}
              onClick={onClearQuote}
              className="shrink-0 rounded p-0.5 text-fg-subtle hover:bg-raised/70 hover:text-fg"
            >
              <svg
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.5}
                strokeLinecap="round"
                aria-hidden="true"
                className="h-3 w-3"
              >
                <path d="M2.5 2.5l7 7M9.5 2.5l-7 7" />
              </svg>
            </button>
          </div>
        )}
        <div
          data-testid="side-composer-card"
          className="composer-card-surface flex flex-col rounded-2xl border border-line bg-surface transition-colors focus-within:border-line-strong"
        >
          <textarea
            ref={inputRef}
            data-testid="side-chat-input"
            value={text}
            onChange={(e) => handleDraftChange(e.target.value)}
            onCompositionStart={ime.onCompositionStart}
            onCompositionEnd={ime.onCompositionEnd}
            onBlur={() => ime.resetComposition()}
            onKeyDown={(e) => {
              if (isImeEnter(e, ime.composing.current)) return;
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void handleSubmit();
              }
            }}
            disabled={opening}
            rows={3}
            placeholder={
              hasQuote
                ? t("chat.quote.sideInputPlaceholder")
                : t("input.placeholder.desktop")
            }
            className="min-w-0 w-full resize-none bg-transparent px-3.5 pb-1 pt-2.5 text-sm text-fg placeholder:text-fg-faint/60 focus:outline-none disabled:opacity-50"
          />
          <div className="flex items-center justify-end gap-2 px-3 pb-2.5">
            {running ? (
              <button
                type="button"
                onClick={() => void onStop()}
                disabled={stopping}
                aria-label={stopping ? t("input.stopping") : t("input.stop")}
                title={stopping ? t("input.stopping") : t("input.stop")}
                aria-busy={stopping || undefined}
                className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-stop-bg text-stop-fg transition-colors hover:bg-stop-hover disabled:cursor-not-allowed disabled:opacity-50"
              >
                <svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
                  <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
                </svg>
              </button>
            ) : (
              <button
                type="button"
                onClick={() => void handleSubmit()}
                disabled={!canSend}
                aria-label={t("input.send")}
                title={t("input.send")}
                className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-blue-600 text-white transition-colors hover:bg-blue-500 disabled:cursor-not-allowed disabled:bg-blue-600/35 disabled:hover:bg-blue-600/35"
              >
                <svg
                  viewBox="0 0 16 16"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth={2}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                  className="h-4 w-4"
                >
                  <path d="M8 12.5V3.5" />
                  <path d="M4.25 7.25 8 3.5l3.75 3.75" />
                </svg>
              </button>
            )}
          </div>
        </div>
      </div>
      <div
        data-side-chat-footer=""
        aria-hidden="true"
        className="flex h-[var(--app-footer-height)] shrink-0 items-center border-t border-line bg-panel px-3"
      />
    </div>
  );
}
