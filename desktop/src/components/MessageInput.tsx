import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ClipboardEvent as ReactClipboardEvent, type ReactNode, type Ref } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { AttachmentChips } from "./AttachmentChips";
import { QuoteChips } from "./QuoteChips";
import { LinkPopover } from "./LinkPopover";
import { ModeChip } from "./ModeChip";
import { SlashPopup } from "./SlashPopup";
import {
  DraftUndoStack,
  applyLinkToSelection,
  deleteBackwardAtomic,
  deleteForwardAtomic,
  normalizeHttpUrl,
  normalizeSelectionForLinks,
  reconcileLinksAfterTextChange,
  stepCursorLeft,
  stepCursorRight,
  unlinkToken,
  updateLinkUrl,
  type DraftInlineLink,
  type DraftSnapshot,
  type InlineLinkEdit,
} from "../lib/inlineLinks";
import { isRemoteClient, openExternalLink } from "../lib/platform";
import { filterCommands, getSlashPersistentEnabled, parseSlashInput, subscribeSlashPersistentEnabled } from "../lib/slash";
import { sideInputPolicy, type SideCommand } from "../lib/sideCommands";
import { isImeEnter, useImeGuard } from "../lib/imeEnter";
import { computeComposerTextareaMetrics, measureTextareaMinHeight } from "../lib/composerHeight";
import type { ThreadMode } from "../lib/threadPermissionMode";
import type { PendingAttachment } from "../lib/attachmentLimits";
import type { PendingQuote } from "../lib/textQuoteAnchor";
import type { ImageReadCall } from "../lib/useImageData";
import { useI18n } from "../lib/i18n";

type LinkPopoverState =
  | { mode: "create"; selStart: number; selEnd: number }
  | { mode: "edit"; linkId: string; selStart: number; selEnd: number };

/** 输入框所属会话的形状。既有调用点不需要关心它（见 `DEFAULT_CONVERSATION`）。 */
export interface ComposerConversation {
  view: "main" | "side";
  /** 该宿主是否声明了 `side_conversation_v2`。 */
  supported: boolean;
  /** 本设备能否下发 Control 类操作（Observe 不能）。 */
  canControl: boolean;
}

/** 缺省上下文：主会话、宿主支持、可控制。 */
const DEFAULT_CONVERSATION: ComposerConversation = {
  view: "main",
  supported: true,
  canControl: true,
};

/** Split the draft text into plain runs and `@token` spans (mirror layer only). */
function renderMirrorContent(text: string, links: DraftInlineLink[]): ReactNode[] {
  if (links.length === 0) return [text];
  const ordered = [...links]
    .filter((l) => l.start >= 0 && l.end <= text.length && l.start < l.end)
    .sort((a, b) => a.start - b.start);
  const out: ReactNode[] = [];
  let cursor = 0;
  for (const link of ordered) {
    if (link.start < cursor) continue;
    if (link.start > cursor) out.push(text.slice(cursor, link.start));
    const slice = text.slice(link.start, link.end);
    out.push(
      <span
        key={link.id}
        data-inline-link-id={link.id}
        className="rounded-sm bg-accent-soft text-fg"
      >
        {slice}
      </span>,
    );
    cursor = link.end;
  }
  if (cursor < text.length) out.push(text.slice(cursor));
  return out;
}

export function MessageInput({
  turnActive,
  onSend,
  onInterrupt,
  mode,
  onModeChange,
  onSlashCommand,
  value,
  onDraftChange,
  draftLinks,
  onDraftStateChange,
  attachments,
  quotes = [],
  activeQuoteId = null,
  onSelectQuote = () => {},
  onRemoveQuote = () => {},
  onPickAttachments,
  isMobile = false,
  onRemoveAttachment,
  threadId = null,
  call,
  disabled = false,
  modelPicker,
  cardRef,
  dropActive = false,
  caretSeek = null,
  onCaretChange,
  conversation = DEFAULT_CONVERSATION,
  onSideCommand = null,
  onSubmitSide = null,
  conversationKey = "",
  compacting = false,
  stopping = false,
  variant = "chat",
}: {
  turnActive: boolean;
  onSend: (text: string) => Promise<boolean>;
  onInterrupt: () => void;
  mode: ThreadMode | null;
  onModeChange: (mode: ThreadMode) => void;
  onSlashCommand: (name: string, args: string | null) => boolean | Promise<boolean>;
  /**
   * 文本框内容，由父级按 session 提供（不是本组件的内部状态）。
   *
   * 草稿属于「那个会话」，不属于「这个输入框」：受控后切换 session 时父级直接
   * 换掉 value，上一处的文字留在原 session 的 `draft` 里，不会跟着跑到新会话。
   */
  value: string;
  /** 编辑默认写当前会话；异步清稿显式指定提交时的 threadId。 */
  onDraftChange: (text: string, threadId?: string | null) => void;
  /**
   * 当前草稿的行内链接（UTF-16 偏移，覆盖前导 `@` 的整段 token）。与 `value`
   * 同理由父级按会话保管；缺省时组件退化为内部状态（既有调用点无链接编辑）。
   */
  draftLinks?: DraftInlineLink[];
  /**
   * 文本与链接同步变化时通知父级（输入、粘贴转链接、原子删除、取消链接、撤销/重做）。
   * 既有 `onDraftChange` 仍会照常调用以兼容旧行为。
   */
  onDraftStateChange?: (
    text: string,
    links: DraftInlineLink[],
    threadId?: string | null,
  ) => void;
  /**
   * 当前会话待发送的附件，父级按 session 保管（与 `value` 同理：附件属于会话）。
   *
   * 移除与「发送成功后清空」都由父级做：前者是父级的状态，后者是父级才知道的
   * 知识（`onSend` 返回 true 才代表服务端收下了这一轮）。
   */
  attachments: PendingAttachment[];
  /**
   * 当前会话待发送的引用（从消息里选中的片段），与 `attachments` 同理由父级按
   * session 保管：发送成功后清空、移除都由父级裁决。缺省 `[]`，既有调用点无需改动。
   */
  quotes?: PendingQuote[];
  /** 当前在消息里高亮/选中的引用 id；与 `QuoteChips` 激活态联动。 */
  activeQuoteId?: string | null;
  /** 点击某个引用 chip 本体（选中）。 */
  onSelectQuote?: (id: string) => void;
  /** 点击某个引用 chip 的 `×`（移除）。 */
  onRemoveQuote?: (id: string) => void;
  /**
   * 用户点了回形针：打开文件选择器是父级的事（Tauri dialog 在 App 里）。
   *
   * 文档与图片共用一个入口：一次选择里可以混选，分类由父级按扩展名判定（见
   * `App` 的 `pickAttachments`）。两个白名单互斥，故路径的扩展名足以分流。
   */
  onPickAttachments: () => void;
  /**
   * 手机端（配对 iPhone / iOS webview）：软键盘没有 Shift 键，回车恒为
   * `shiftKey === false`。此时把回车让给「换行」，发送与命令执行收敛到一颗主动作
   * 按钮（有输入即 Send、空稿为 Stop、命令为「执行命令」）。桌面端为 false，
   * 运行中也可通过 Enter/Send 提交。
   */
  isMobile?: boolean;
  /** 用户移除了某个 chip；参数是附件的本地路径。 */
  onRemoveAttachment: (path: string) => void;
  /**
   * 当前会话 id 与图片读取接缝，只为待发图片 chip 上的缩略图存在；原样透传给
   * `AttachmentChips`。`call` **必填**（此前可选并带 `NO_READ` 兜底，会让漏注入
   * 时静默降级成失败 chip）且**必须稳定引用**（`App` 的 `imageCall`），否则每张
   * 缩略图都会随每次渲染重新分片拉取。
   */
  threadId?: string | null;
  call: ImageReadCall;
  /**
   * 没有当前 session 时置灰整个输入区（App 不会无会话渲染它，这一层是护栏）：
   * 否则会留下一个能敲字、却因无处存放草稿而静默丢字的文本框。
   */
  disabled?: boolean;
  /**
   * 追加在工具栏里的控件（与 ModeChip / 发送按钮同一区域，居发送按钮左侧）。当前由
   * App 传入会话级模型下拉；`MessageInput` 不关心它是什么，只负责给它一个位置。
   */
  modelPicker?: ReactNode;
  /**
   * 卡片元素本身的 ref：上层（`App` 的拖放落点判定）需要卡片的矩形来算"拖到这里
   * 才算数"。DOM 归属仍在本组件，故由本组件挂到卡片上，而不是让上层去查 DOM。
   */
  cardRef?: Ref<HTMLDivElement>;
  /**
   * 拖拽悬停在卡片上：整卡加一圈高亮，让"这里可以放"一眼可见。
   *
   * 用 `ring`（box-shadow）而非换 `border-*` 类：基础类里的 `border-line-strong`
   * 是本卡边框的唯一来源（既有测试逐字节断言它），再叠一条 `border-*` 谁生效取决于
   * 生成样式顺序，不可靠。
   */
  dropActive?: boolean;
  /**
   * 请求把光标放到 `pos`。带 `seq` 是为了让**连续两次落在同一位置**也能各生效一次
   * ——否则两次拖入的参数对象相等，effect 依赖判不出变化。
   */
  caretSeek?: { seq: number; pos: number } | null;
  /**
   * 用户当前的光标位置，报给上层。上层记着它，拖入时才知道该往哪里插。
   */
  onCaretChange?: (caret: number) => void;
  /**
   * 这个输入框属于哪条会话，以及它能不能下发 Control 操作。
   *
   * 缺省是 `main` / 支持 / 可控制 / 无附件：既有调用点逐字节不变。旁支传入
   * `view: "side"`，`supported`/`canControl` 来自该宿主的握手结果。
   *
   * 为什么把 `supported`/`canControl` 放在这里而不是组件去查全局：一个进程
   * 同时连本地与 N 个远端项目，它们的答案各不相同。查「当前连接」的那一份
   * 会把一台只读的远端设备渲染成可写。
   */
  conversation?: ComposerConversation;
  /**
   * 旁支命令的执行入口（`open`/`back`/`close` 与旁支作用域内的状态命令）。
   *
   * 缺省 `null`：没有接旁支的调用点保持原样，旁支命令只会被当成普通文本——
   * 这与改动前的行为一致（`side` 那时不是目录里的命令）。
   */
  onSideCommand?: ((command: SideCommand) => boolean | Promise<boolean>) | null;
  /**
   * 旁支的普通文本提交。
   *
   * 单活 hook（`useSideSession.submit`）自己负责清稿与失败留稿：受理成功才清，
   * 失败把原文留在草稿里并可被 dismiss。本组件只负责「别重复发」这一层
   * （`takeLock` 按会话身份），不参与清稿判定。
   */
  onSubmitSide?: ((text: string) => Promise<unknown>) | null;
  /**
   * 当前会话的完整身份（主会话是父身份，旁支是含 generation 的完整序列化）。
   *
   * 只用来隔离本地 latch：一次还在路上的提交，其 `finally` 不能清掉用户切到
   * 另一条会话之后新建的那次提交。
   */
  conversationKey?: string;
  /**
   * 本会话正在执行 `/compact`（按会话隔离，别的会话不受影响）。
   *
   * 只拦**提交**，不冻结编辑器：压缩期间用户仍要能把下一条消息先写好，压缩回包
   * 后直接接着发。所以这里既不禁用 textarea，也不清掉已输入的内容，只把 Send
   * 按钮文案换成「压缩中…」并挡掉点击与 Enter（Enter 也走 `handleSendClick`）。
   */
  compacting?: boolean;
  /**
   * 本会话的停止请求正在途：Stop 按钮禁用重复点击并显示环形加载动画。
   */
  stopping?: boolean;
  /**
   * 输入框的两种形态。
   *
   * - `"chat"`（缺省）：停靠在对话流底部的底栏形态，既有全部调用点逐字节不变。
   * - `"home"`：空会话首页里的浮起卡片，不画底栏边框与底色，直接融进主画布。
   *
   * 两者共用同一套输入、IME、斜杠命令、附件与中断逻辑，差异只在容器内边距、
   * 圆角与阴影档位。
   */
  variant?: "chat" | "home";
}) {
  const { t } = useI18n();
  // `persistent_mode` 开关翻转时重渲染：`filterCommands` 读模块级门控值，不订阅的话
  // 开关在别处拨完，弹窗候选要等到下一次输入才会更新。
  useSyncExternalStore(subscribeSlashPersistentEnabled, getSlashPersistentEnabled);
  const [inflightKeys, setInflightKeys] = useState<readonly string[]>([]);
  // Latch: whether the popup should currently be offered. Escape clears it to
  // dismiss; typing re-arms it from the text's own shape (see onChange).
  const [popupOpen, setPopupOpen] = useState(false);
  const [selected, setSelected] = useState(0);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  // Enter that confirms an IME candidate must not send the message; see
  // `isImeCompositionKey` for why keyCode 229 is the load-bearing check here.
  const ime = useImeGuard();

  // Inline links: the parent owns `draftLinks` together with `value` (same
  // per-thread isolation). Call sites that omit `draftLinks` get an internal
  // fallback so local link edits still work inside this instance.
  const [internalLinks, setInternalLinks] = useState<DraftInlineLink[]>([]);
  const links = draftLinks ?? internalLinks;
  const linksRef = useRef(links);
  linksRef.current = links;
  const valueRef = useRef(value);
  valueRef.current = value;
  // Last text this component emitted or saw. Used to distinguish an external
  // `value` change (slash completion, drop insertion, parent clear) from the
  // echo of our own `onDraftChange` when `draftLinks` is omitted.
  const lastExternalTextRef = useRef(value);
  const [linkPopover, setLinkPopover] = useState<LinkPopoverState | null>(null);
  const [hoveredLinkId, setHoveredLinkId] = useState<string | null>(null);
  const mirrorRef = useRef<HTMLDivElement>(null);
  const undoRef = useRef(new DraftUndoStack());
  const pendingSelectionRef = useRef<{ start: number; end: number } | null>(null);
  const compositionRef = useRef<{ text: string; links: DraftInlineLink[] } | null>(null);

  // An async receipt belongs to its original thread and draft, not whichever
  // thread happens to be visible when the request resolves.
  const latestDraft = useRef({ threadId, value });
  latestDraft.current = { threadId, value };
  /**
   * 在途提交的会话集合（既是「别重复发」的锁，也是 Send 置灰的依据）。
   *
   * 必须是**按会话**的：本组件在所有会话之间复用同一个实例，一个全局布尔会让
   * 甲会话的长请求（`/compact` 要调一次 provider 生成摘要、可以持续十几秒，且
   * 客户端侧没有超时）把乙会话的 Send 一起冻住——现象就是「一个会话压缩，全局
   * 都发不出消息」。
   *
   * 集合同时解决了配对问题：`finally` 用**提交时捕获的** key 解锁，而不是用
   * 回调那一刻的 `conversationKey`。否则用户在一次提交在途时切走，回包落地的
   * 解锁会因为 key 不匹配而变成空操作，那条会话就被永久锁死了。
   */
  const inflight = useRef(new Set<string>());
  const enterInflight = (key: string): boolean => {
    if (inflight.current.has(key)) return false;
    inflight.current.add(key);
    setInflightKeys([...inflight.current]);
    return true;
  };
  const leaveInflight = (key: string) => {
    if (!inflight.current.delete(key)) return;
    setInflightKeys([...inflight.current]);
  };
  /** 当前会话是否有一次提交还没回包。只影响它自己的 Send。 */
  const sending = inflightKeys.includes(conversationKey);
  const takeLock = (): string | null => (enterInflight(conversationKey) ? conversationKey : null);
  const releaseLock = (owner: string) => leaveInflight(owner);
  const clearSubmittedDraft = (submittedText: string) => {
    if (latestDraft.current.threadId === threadId && latestDraft.current.value === submittedText) {
      onDraftChange("", threadId);
      if (draftLinks === undefined) {
        setInternalLinks([]);
        lastExternalTextRef.current = "";
      }
      valueRef.current = "";
      linksRef.current = [];
      onDraftStateChange?.("", [], threadId);
      undoRef.current.reset();
      setLinkPopover(null);
    }
  };

  /* ── inline-link editing (mirror layer, Cmd+K, atomic delete, undo) ─────── */

  const snapshotFor = (selectionStart: number, selectionEnd: number): DraftSnapshot => ({
    text: valueRef.current,
    links: linksRef.current.map((l) => ({ ...l })),
    selectionStart,
    selectionEnd,
  });

  const snapshotCurrent = (): DraftSnapshot => {
    const el = inputRef.current;
    const start = el?.selectionStart ?? valueRef.current.length;
    const end = el?.selectionEnd ?? start;
    return snapshotFor(start, end);
  };

  const sameLinks = (a: DraftInlineLink[], b: DraftInlineLink[]): boolean =>
    a.length === b.length &&
    a.every(
      (l, i) =>
        l.id === b[i].id &&
        l.start === b[i].start &&
        l.end === b[i].end &&
        l.label === b[i].label &&
        l.url === b[i].url,
    );

  const emitDraftState = (
    nextText: string,
    nextLinks: DraftInlineLink[],
    opts: {
      threadId?: string | null;
      selection?: { start: number; end: number };
      linkOnly?: boolean;
    } = {},
  ) => {
    if (draftLinks === undefined && !sameLinks(nextLinks, linksRef.current)) {
      setInternalLinks(nextLinks);
    }
    // Synchronous ref sync: a trailing native `onChange` (or an IME
    // compositionend→onChange ordering race) must reconcile from the state we
    // just emitted, not from the pre-render one.
    valueRef.current = nextText;
    linksRef.current = nextLinks;
    if (draftLinks === undefined) lastExternalTextRef.current = nextText;
    if (opts.selection) pendingSelectionRef.current = opts.selection;
    if (!opts.linkOnly) {
      if (opts.threadId === undefined) onDraftChange(nextText);
      else onDraftChange(nextText, opts.threadId);
    }
    onDraftStateChange?.(nextText, nextLinks, opts.threadId);
  };

  const applyEditResult = (edit: InlineLinkEdit) => {
    emitDraftState(edit.text, edit.links, {
      selection: { start: edit.caret, end: edit.caret },
    });
  };

  const applyUndo = (): boolean => {
    const prev = undoRef.current.undo(snapshotCurrent());
    if (!prev) return false;
    emitDraftState(prev.text, prev.links, {
      selection: { start: prev.selectionStart, end: prev.selectionEnd },
    });
    return true;
  };

  const applyRedo = (): boolean => {
    const next = undoRef.current.redo(snapshotCurrent());
    if (!next) return false;
    emitDraftState(next.text, next.links, {
      selection: { start: next.selectionStart, end: next.selectionEnd },
    });
    return true;
  };

  const restoreSelection = (sel: { start: number; end: number }) => {
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(sel.start, sel.end);
  };

  const handleLinkShortcut = (el: HTMLTextAreaElement) => {
    if (!inlineLinksEnabled) return;
    const start = el.selectionStart;
    const end = el.selectionEnd;
    if (start < end) {
      const slice = valueRef.current.slice(start, end);
      if (!slice.trim() || slice.includes("\n") || slice.includes("\r")) return;
      setLinkPopover({ mode: "create", selStart: start, selEnd: end });
      return;
    }
    const linksNow = linksRef.current;
    const hit =
      linksNow.find((l) => l.start === start || l.end === start) ??
      linksNow.find((l) => l.start < start && start < l.end);
    if (hit) {
      setLinkPopover({ mode: "edit", linkId: hit.id, selStart: start, selEnd: end });
    }
  };

  const finishComposition = (finalText: string) => {
    const start = compositionRef.current;
    compositionRef.current = null;
    ime.onCompositionEnd();
    if (!start) return;
    const nextLinks = reconcileLinksAfterTextChange(start.text, finalText, start.links);
    if (start.links.length > 0 || nextLinks.length > 0) {
      emitDraftState(finalText, nextLinks);
    }
    // Keep refs in sync even when nothing was emitted: a trailing `onChange`
    // (compositionend can fire before the final change in WKWebView) then
    // reconciles from the final state instead of dropping the links.
    valueRef.current = finalText;
    linksRef.current = nextLinks;
    if (draftLinks === undefined) {
      lastExternalTextRef.current = finalText;
      setInternalLinks((prev) => (sameLinks(nextLinks, prev) ? prev : nextLinks));
    }
  };

  const handlePaste = (e: ReactClipboardEvent<HTMLTextAreaElement>) => {
    if (!inlineLinksEnabled) return;
    const el = e.currentTarget;
    if (ime.composing.current || compositionRef.current !== null) return;
    if (el.selectionStart >= el.selectionEnd) return;
    const raw = e.clipboardData?.getData("text/plain") ?? "";
    if (!raw || /[\r\n]/.test(raw.trim())) return;
    // Only explicit http(s) URLs: `allowImplicitHttps` would treat any plain
    // single word ("React", "42") as a host and hijack normal paste-over-selection.
    const normalized = normalizeHttpUrl(raw, false);
    if (!normalized) return;
    const edit = applyLinkToSelection(
      valueRef.current,
      linksRef.current,
      el.selectionStart,
      el.selectionEnd,
      normalized,
    );
    if (!edit) return;
    e.preventDefault();
    undoRef.current.push(snapshotCurrent());
    applyEditResult(edit);
  };

  const linkAtPoint = (clientX: number, clientY: number): DraftInlineLink | null => {
    const mirror = mirrorRef.current;
    if (!mirror) return null;
    const spans = Array.from(
      mirror.querySelectorAll<HTMLElement>("[data-inline-link-id]"),
    );
    for (const span of spans) {
      const id = span.getAttribute("data-inline-link-id");
      const link = linksRef.current.find((l) => l.id === id);
      if (!link) continue;
      const rects = Array.from(span.getClientRects());
      if (rects.length === 0) {
        const r = span.getBoundingClientRect();
        if (
          (r.width > 0 || r.height > 0) &&
          clientX >= r.left &&
          clientX <= r.right &&
          clientY >= r.top &&
          clientY <= r.bottom
        ) {
          return link;
        }
        continue;
      }
      for (const r of rects) {
        if (
          clientX >= r.left &&
          clientX <= r.right &&
          clientY >= r.top &&
          clientY <= r.bottom
        ) {
          return link;
        }
      }
    }
    return null;
  };

  const handlePopoverConfirm = (url: string) => {
    const pop = linkPopover;
    if (!pop) return;
    if (pop.mode === "create") {
      const edit = applyLinkToSelection(
        valueRef.current,
        linksRef.current,
        pop.selStart,
        pop.selEnd,
        url,
      );
      if (!edit) {
        setLinkPopover(null);
        restoreSelection({ start: pop.selStart, end: pop.selEnd });
        return;
      }
      undoRef.current.push(snapshotFor(pop.selStart, pop.selEnd));
      setLinkPopover(null);
      applyEditResult(edit);
      return;
    }
    const nextLinks = updateLinkUrl(linksRef.current, pop.linkId, url);
    if (!nextLinks) {
      setLinkPopover(null);
      restoreSelection({ start: pop.selStart, end: pop.selEnd });
      return;
    }
    undoRef.current.push(snapshotFor(pop.selStart, pop.selEnd));
    setLinkPopover(null);
    emitDraftState(valueRef.current, nextLinks, {
      selection: { start: pop.selStart, end: pop.selEnd },
      linkOnly: true,
    });
  };

  const handlePopoverUnlink = () => {
    const pop = linkPopover;
    if (!pop || pop.mode !== "edit") return;
    const edit = unlinkToken(valueRef.current, linksRef.current, pop.linkId);
    if (!edit) {
      setLinkPopover(null);
      return;
    }
    undoRef.current.push(snapshotFor(pop.selStart, pop.selEnd));
    setLinkPopover(null);
    applyEditResult(edit);
  };

  const handlePopoverOpen = (url: string) => {
    void openExternalLink(url, { remote: isRemoteClient(), native: openUrl }).catch(() => {});
    const pop = linkPopover;
    setLinkPopover(null);
    if (pop) restoreSelection({ start: pop.selStart, end: pop.selEnd });
  };

  const handlePopoverCancel = () => {
    const pop = linkPopover;
    setLinkPopover(null);
    if (pop) restoreSelection({ start: pop.selStart, end: pop.selEnd });
  };

  const text = value;
  const parsed = parseSlashInput(text);
  /**
   * 这条输入该做什么。**所有入口都问它**：Enter、Send、禁用判定、手机例外。
   *
   * 散落成三处各自判断的话，旁支与手机的运行中规则会各长出一个例外，而第四个
   * 入口（新加的按钮、补全确认）永远会漏掉其中一个。
   */
  /**
   * 待发送的「附件类」内容总数：附件 + 引用。对策略而言两者等价——都是「有内容
   * 但可以没有文字」的待发载荷，也都不允许和命令同时出现。
   */
  const totalAttachmentCount = attachments.length + quotes.length;
  /** 策略的会话侧输入（与文本无关的那一半），供弹窗补全确认时复用。 */
  const policyContext = {
    platform: (isMobile ? "mobile" : "desktop") as "mobile" | "desktop",
    view: conversation.view,
    running: turnActive,
    attachmentCount: totalAttachmentCount,
    supported: conversation.supported,
    canControl: conversation.canControl,
  };
  const policy = sideInputPolicy({ ...policyContext, text });
  /**
   * 有没有一条**可执行**的命令（而不是普通文字）。
   *
   * 命令优先于发送：用户敲了 `/btw ...` 却点了 Send，会以为功能不存在。手机上
   * 为真时主动作切到「执行命令」（仪表盘上仍只有一颗按钮）。
   */
  const hasSideCommand =
    policy.action === "executeSideCommand" &&
    (isMobile || conversation.view === "side");
  const isSideView = conversation.view === "side";
  // Inline-link editing needs somewhere to store the bindings: the parent
  // owns `draftLinks` + `onDraftStateChange`, or (when `draftLinks` is omitted)
  // this instance keeps an internal fallback. Side conversations deliberately
  // have neither (MainLayout passes `draftLinks={[]}` with no state callback),
  // so every link-editing entry point must stay inert there — otherwise a
  // Cmd+K / URL-paste would rewrite the selection into `@label` while silently
  // dropping the link.
  const inlineLinksEnabled =
    !isSideView && (draftLinks === undefined || onDraftStateChange !== undefined);
  // Command names contain no spaces (the catalog has no argument-bearing
  // names), so a space means the caret left the name for the argument list and
  // the popup closes. A bare `/` opens the popup too, even though
  // `parseSlashInput("/")` is `{ kind: "none" }` — a lone slash names no
  // command but is still the moment the user asked for the menu.
  const typingName = /^\/[^\s/]*$/.test(text.trim());
  const showPopup = popupOpen && typingName;
  const options = showPopup ? filterCommands(parsed.kind === "command" ? parsed.name : "") : [];

  useEffect(() => {
    setSelected(0);
  }, [text]);

  // 上层插入路径后请求把光标放回插入点：受控 textarea 的文本由父级换掉，光标
  // 会跳到末尾，不这样摆一次，用户就得手动点回来。
  useEffect(() => {
    if (caretSeek === null) return;
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(caretSeek.pos, caretSeek.pos);
  }, [caretSeek]);

  // After a controlled edit produced by an inline-link action (paste, atomic
  // delete, undo/redo, unlink), put the caret where the engine said it belongs.
  // Keep the mirror's box exactly over the textarea (not the toolbar below it):
  // as the textarea auto-grows and eventually switches to internal scroll, the
  // highlight layer must track its exact clientHeight and scroll offsets.
  const syncMirrorBox = () => {
    const mirror = mirrorRef.current;
    const el = inputRef.current;
    if (!mirror || !el) return;
    mirror.style.height = `${el.clientHeight}px`;
    mirror.scrollTop = el.scrollTop;
    mirror.scrollLeft = el.scrollLeft;
  };

  const lastWidthRef = useRef<number>(0);
  /**
   * 上次**完整测量**的缓存。单行短文本 + 宽度未变时跳过 `style.height = "auto"`
   * 强制重排（每次击键都会让浏览器同步回排一次）。
   *
   * 只有上次完整测量确实落在原生 `rows` 高度（`heightPx === null` 且测到了真实
   * `scrollHeight > 0`）才建立基线；`singleLineCapacity` 是按「最坏情况每个字符
   * 占满一个字号宽」推导的保守上界，保证跳过的文本即便全是全角字符也不会超过
   * 3 行（`rows={3}`）。
   */
  const heightCacheRef = useRef<{
    width: number;
    nativeBaseline: boolean;
    singleLineCapacity: number;
  } | null>(null);
  const syncTextareaHeight = () => {
    const el = inputRef.current;
    if (!el) return;
    const width = el.clientWidth;
    const cache = heightCacheRef.current;
    // 单行短文本短路径：无换行、宽度未变、字符数不超过保守的单行容量上界，
    // 且上次完整测量已确认落在原生高度。此时高度一定仍是原生 `rows` 高度，
    // 无需 `style.height = "auto"` + 读 `scrollHeight`（会强制同步布局）。
    if (
      cache !== null &&
      cache.nativeBaseline &&
      width > 0 &&
      Math.abs(width - cache.width) <= 0.5 &&
      cache.singleLineCapacity > 0 &&
      !/[\r\n]/.test(value) &&
      value.length <= cache.singleLineCapacity
    ) {
      syncMirrorBox();
      return;
    }
    const prevScrollTop = el.scrollTop;
    el.style.height = "auto";
    const minHeight = measureTextareaMinHeight(el, 3);
    const viewportHeight = typeof window !== "undefined" ? window.innerHeight : 0;
    const measuredScrollHeight = el.scrollHeight;
    const metrics = computeComposerTextareaMetrics({
      scrollHeight: measuredScrollHeight,
      minHeight,
      variant,
      isMobile,
      viewportHeight,
    });
    el.style.height = metrics.heightPx === null ? "" : `${metrics.heightPx}px`;
    el.style.overflowY = metrics.overflowY;
    if (metrics.overflowY === "auto") {
      el.scrollTop = prevScrollTop;
    }
    // 更新缓存。容量只在**宽度 > 0 且能读到字号**时有效（jsdom 无布局时为 0，
    // 永远退回完整测量，不影响既有单测）。
    let singleLineCapacity = 0;
    if (
      typeof window !== "undefined" &&
      typeof window.getComputedStyle === "function" &&
      width > 0
    ) {
      const style = window.getComputedStyle(el);
      const fontSize = Number.parseFloat(style.fontSize);
      const num = (v: string) => {
        const parsed = Number.parseFloat(v);
        return Number.isFinite(parsed) ? parsed : 0;
      };
      const horizontalChrome =
        num(style.paddingLeft) +
        num(style.paddingRight) +
        num(style.borderLeftWidth) +
        num(style.borderRightWidth);
      const contentWidth = width - horizontalChrome;
      if (Number.isFinite(fontSize) && fontSize > 0 && contentWidth > 0) {
        // rows = 3：每行最多容纳 floor(内容宽 / 字号) 个全角字符。
        singleLineCapacity = Math.floor(contentWidth / fontSize) * 3;
      }
    }
    heightCacheRef.current = {
      width,
      nativeBaseline: metrics.heightPx === null && measuredScrollHeight > 0,
      singleLineCapacity,
    };
    syncMirrorBox();
  };

  const syncTextareaHeightRef = useRef(syncTextareaHeight);
  syncTextareaHeightRef.current = syncTextareaHeight;

  useLayoutEffect(() => {
    syncTextareaHeight();
  }, [value, links, variant, isMobile]);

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
      } else {
        syncMirrorBox();
      }
    });
    observer.observe(el);
    return () => {
      window.removeEventListener("resize", handleWindowResize);
      observer.disconnect();
    };
  }, []);

  useLayoutEffect(() => {
    const sel = pendingSelectionRef.current;
    if (!sel) return;
    pendingSelectionRef.current = null;
    const el = inputRef.current;
    if (!el) return;
    const start = Math.max(0, Math.min(el.value.length, sel.start));
    const end = Math.max(0, Math.min(el.value.length, sel.end));
    el.focus();
    el.setSelectionRange(start, end);
  }, [value, links]);

  // Switching threads swaps the draft (and links) under this instance: drop the
  // per-draft popover, hover state and undo history so they never leak across.
  useEffect(() => {
    setLinkPopover(null);
    setHoveredLinkId(null);
    undoRef.current.reset();
    compositionRef.current = null;
  }, [threadId]);

  // When the parent clears the controlled draft (e.g. optimistic clear on send),
  // drop stale undo history and link popover/hover state so Cmd+Z cannot resurrect
  // already-submitted text.
  useEffect(() => {
    if (value === "" && links.length === 0) {
      setLinkPopover(null);
      setHoveredLinkId(null);
      undoRef.current.reset();
    }
  }, [value, links.length]);

  // Uncontrolled fallback (`draftLinks` omitted): when the parent changes
  // `value` outside our own emit path (slash completion, drop insertion,
  // parent clear, thread switch), translate the stale offsets or drop them.
  useEffect(() => {
    if (draftLinks !== undefined) {
      lastExternalTextRef.current = value;
      return;
    }
    if (value === lastExternalTextRef.current) return;
    const prevText = lastExternalTextRef.current;
    lastExternalTextRef.current = value;
    const nextLinks =
      value === ""
        ? []
        : reconcileLinksAfterTextChange(prevText, value, linksRef.current);
    linksRef.current = nextLinks;
    setInternalLinks((prev) => (sameLinks(nextLinks, prev) ? prev : nextLinks));
  }, [value, draftLinks]);

  /**
   * 旁支里的一次普通提交。
   *
   * 三态收据都不在这里清稿：`accepted` 由 store 按「身份 + 草稿修订」清，
   * `rejected` 把原文留在输入框（用户能直接改），`uncertain` 保持 pending 并
   * 拒绝重复发送。组件层唯一能做的事是「别再发一次」。
   */
  const handleSideSend = async () => {
    if (!text.trim() || disabled || onSubmitSide === null) return;
    const owner = takeLock();
    if (owner === null) return;
    const submitted = text;
    try {
      await onSubmitSide(submitted);
    } finally {
      releaseLock(owner);
    }
  };

  const handleSend = async () => {
    // 附件/引用本身就是一条消息：只要有文字**或**至少一个附件/引用就可以发；
    // 两者都空时才拦住（空 turn 没有意义）。
    if ((!text.trim() && totalAttachmentCount === 0) || disabled) return;
    const owner = takeLock();
    if (owner === null) return;
    try {
      const ok = await onSend(text);
      // Only discard the draft once the send was actually accepted; otherwise
      // the user's text would be lost on a rejected turn/start.
      if (ok) clearSubmittedDraft(text);
    } finally {
      releaseLock(owner);
    }
  };

  /**
   * Commands and text share a submission lock, including same-tick Enter.
   *
   * 守卫不再在这里判「手机运行中」：那条规则属于策略（见 `policy`），在这里
   * 再判一次就会与策略分叉——旁支命令恰恰是手机运行中的合法例外。
   */
  const runSlash = async (name: string, args: string | null) => {
    if (disabled) return;
    const owner = takeLock();
    if (owner === null) return;
    // 先关补全弹窗再等命令：`/compact` 要调一次 provider 生成摘要，可以挂十几秒，
    // 期间让菜单一直悬在输入框上方既挡视线又像「命令还没发出去」。
    setPopupOpen(false);
    try {
      if (await onSlashCommand(name, args)) {
        clearSubmittedDraft(text);
      }
    } finally {
      releaseLock(owner);
    }
  };

  /** 执行旁支命令。**所有**里层命令都交给 `onSideCommand`，绝不溜回父 slash。 */
  const runSideCommand = async (command: SideCommand) => {
    if (disabled) return;
    if (command.kind === "back") {
      // 返回是纯本地动作：不占提交锁、不看 `sending`、不等任何在途请求。
      // 把它排到一次提交后面就等于「网络慢的时候回不去」（spec §4.2）。
      //
      // 受理后仍要清掉**这次提交的命令文本**（与 `runSlash` 同一条规则）：留着
      // `/back` 会让用户下次进来看到输入框里躺着一句命令。清稿条件仍是「正文
      // 与提交时完全一致」，所以不会动他没提交过的编辑。
      if (await onSideCommand?.(command)) clearSubmittedDraft(text);
      return;
    }
    const owner = takeLock();
    if (owner === null) return;
    try {
      // `command` 分支（help/config/usage）也必须走 `onSideCommand`：它读的是
      // 旁支固定的脱敏配置与旁支自己的用量。转给 `onSlashCommand` 会把父的
      // 模型和父的费用显示成旁支的（spec §4.2）。
      const accepted = await (onSideCommand?.(command) ?? false);
      if (accepted) {
        clearSubmittedDraft(text);
        setPopupOpen(false);
      }
    } finally {
      releaseLock(owner);
    }
  };

  /**
   * 策略拦截时的一句话。不清稿、不发请求。
   *
   * 必须**可见**：用户敲了 `/clear` 却什么都没发生时，唯一能解释原因的地方
   * 就是这里。语义上不是错误，所以用中性文字而不是红色横幅。
   */
  const blockedReason = policy.action === "blocked" ? (policy.reason ?? null) : null;

  /**
   * 弹窗补全确认时被策略拒绝的原因。
   *
   * 弹窗里选的命令在确认那一刻才「成为」一段完整文本，必须用**那段文本**再过
   * 一次策略：旁支里选 `/compact`/`/clear`/`/fork` 必须当场拒绝，而不是先执行
   * 再失败，也不是悄悄溜回父 slash。这条状态单独存，`policy` 只描述输入框当前
   * 的真实文本。
   */
  const [commandBlocked, setCommandBlocked] = useState<string | null>(null);

  /**
   * Enter, Send 与手机上的命令按钮**共用**这一条分派。
   *
   * 顺序是：先问策略，再决定是命令、旁支还是普通消息。命令永远不能因为用户
   * 点了按钮而不是按回车就漏给模型——那是「点了 /clear 结果模型收到一段
   * 『/clear』」的由来。
   */
  /**
   * 把「弹窗里选中/确认的一条命令」当成一段完整文本重新裁决。
   *
   * 补全确认与直接键入走**同一条** `sideInputPolicy`：否则旁支里通过弹窗选中的
   * `/clear` 会绕过策略直奔父 slash，而键入同样的文本却会被拦——同一个命令两种
   * 结果，正是 D-P1-1 要堵的洞。被拒时只把原因显示出来，不清稿、不发请求。
   */
  const dispatchCommandText = (commandText: string) => {
    const decision = sideInputPolicy({ ...policyContext, text: commandText });
    if (decision.action === "blocked") {
      setCommandBlocked(decision.reason ?? t("input.blocked"));
      return;
    }
    setCommandBlocked(null);
    if (decision.action === "executeSideCommand" && decision.command) {
      void runSideCommand(decision.command);
      return;
    }
    const cmd = parseSlashInput(commandText);
    if (cmd.kind === "command") void runSlash(cmd.name, cmd.args);
  };

  const handleSendClick = () => {
    // 压缩期间只拦提交。Enter 与 Send 共用这一条分派，所以在这里早退才能同时
    // 挡住两者（按钮的 `disabled` 只挡点击，挡不住键盘）。
    if (compacting) return;
    if (policy.action === "stop" || policy.action === "blocked") return;
    if (policy.action === "executeSideCommand" && policy.command) {
      void runSideCommand(policy.command);
      return;
    }
    if (parsed.kind === "command") {
      // Desktop completion applies equally to Enter and Send. Mobile retains
      // its existing exact-command semantics because it has no Enter-to-send.
      if (!isMobile && showPopup && options.length > 0) {
        const picked = options[Math.min(selected, options.length - 1)];
        dispatchCommandText(`/${picked.name}`);
      } else {
        void runSlash(parsed.name, parsed.args);
      }
      return;
    }
    if (text.trim() === "/") {
      if (!isMobile && showPopup && selected > 0 && options.length > 0) {
        dispatchCommandText(
          `/${options[Math.min(selected, options.length - 1)].name}`,
        );
      }
      return;
    }
    if (isSideView && onSubmitSide !== null) {
      // 旁支正文走收据接口：清稿由 store 按身份与草稿修订裁决，不经父 onSend
      // 那条「true 就清稿」的分支（那会清掉 await 期间的新编辑）。
      void handleSideSend();
      return;
    }
    void handleSend();
  };

  // 「没什么可发」时按钮就该是灰的，而不是点了没反应：文字与附件都是空时才算空；
  // 附件已在路上时按钮要亮着，否则「只发文件」这条路径在 UI 上根本走不通。
  //
  // 旁支里「运行中」时 Send 换成本会话的 Stop（见下方渲染）；策略判 `stop`
  // 时（主视图运行中且草稿为空，桌面与手机统一）保留 Stop，其它情况允许发送。
  //
  // 旁支里不用 `sending` 禁用输入区：一次提交还在路上时用户仍要能编辑、能打
  // `/back`、能点 Stop。「别重复发」由 `takeLock` 按会话身份保证，而不是把整个
  // 编辑器冻住（spec 全局约束「操作锁不禁用整个编辑器」）。
  const sendDisabled =
    disabled ||
    compacting ||
    (sending && !isSideView) ||
    (!text.trim() && totalAttachmentCount === 0) ||
    policy.action === "stop" ||
    policy.action === "blocked";
  // Stop 只受「这个输入区是否可用」约束：`sending` 表示**这次发送还没回包**，
  // 与「服务端这一轮是否在跑」无关——turn/started 可能早已到达、bash 可能已经在
  // 输出，而 Promise 仍挂着。把它算进来会让 Stop 在这段时间里点不动（真机上常见
  // 的「点了没反应」）。同理内容为空也不该灰：打断与有没有内容无关。
  // `stopping` 是另一回事：停止请求已发出，禁用重复点击并给出进度反馈。
  const stopDisabled = disabled || stopping;
  const stopLabel = stopping ? t("input.stopping") : t("input.stop");
  const stopIcon = stopping ? (
    <svg
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      aria-hidden="true"
      className="h-4 w-4 shrink-0 animate-spin"
    >
      <circle cx="8" cy="8" r="5.5" className="opacity-30" />
      <path d="M13.5 8a5.5 5.5 0 0 0-5.5-5.5" strokeLinecap="round" />
    </svg>
  ) : (
    <svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
      <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
    </svg>
  );
  const isHome = variant === "home";

  // 发送按钮是**圆形向上箭头图标按钮**（桌面与手机同一形态）。图标没有可见文字，
  // 可访问名称必须显式给出：`aria-label` / `title` 同时取当前语义名，既有
  // `getByRole("button", { name: "Send" | "压缩中…" })` 选择器因此继续命中。
  // 压缩中改画环形加载图标，避免四个中文字把圆按钮撑变形。
  const sendLabel = compacting ? t("input.compacting") : t("input.send");
  const sendButton = (
    <button
      type="button"
      onClick={handleSendClick}
      disabled={sendDisabled}
      aria-label={sendLabel}
      title={sendLabel}
      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-blue-600 text-white transition-colors hover:bg-blue-500 disabled:cursor-not-allowed disabled:bg-blue-600/35 disabled:hover:bg-blue-600/35 max-md:ml-auto"
    >
      {compacting ? (
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={2}
          aria-hidden="true"
          className="h-4 w-4 animate-spin"
        >
          <circle cx="8" cy="8" r="5.5" className="opacity-30" />
          <path d="M13.5 8a5.5 5.5 0 0 0-5.5-5.5" strokeLinecap="round" />
        </svg>
      ) : (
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
      )}
    </button>
  );

  // 停止按钮与发送按钮共享同一 32×32 圆形槽位；槽位内是居中的圆角实心方块（浅色
  // 黑底白块、深色自动反色为白底黑块），方块 10px（`viewBox 16` 内 10×10、居中偏移 3、圆角 2），
  // 与发送按钮图标同尺度。通过 `aria-label` / `title` 保留 `"Stop"` 可访问名称。
  // `stopping`（停止请求在途）时图标换成环形加载动画、文案换成 `input.stopping`
  // 并加 `aria-busy`，仍留在原槽位，避免 Stop 消失或重复点击。
  const stopButton = (
    <button
      type="button"
      onClick={onInterrupt}
      disabled={stopDisabled}
      aria-label={stopLabel}
      title={stopLabel}
      aria-busy={stopping || undefined}
      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-stop-bg text-stop-fg transition-colors hover:bg-stop-hover disabled:cursor-not-allowed disabled:opacity-50 max-md:ml-auto"
    >
      {stopIcon}
    </button>
  );
  const showStop = turnActive && (isSideView || policy.action === "stop");

  return (
    <div
      data-composer-variant={variant}
      className={isHome ? "relative w-full" : "relative bg-surface pb-3 pt-2"}
    >
      {showPopup && <SlashPopup commands={options} selected={selected} />}
      {linkPopover !== null && (
        <LinkPopover
          key={
            linkPopover.mode === "create"
              ? `create:${linkPopover.selStart}:${linkPopover.selEnd}`
              : `edit:${linkPopover.linkId}`
          }
          mode={linkPopover.mode}
          initialUrl={
            linkPopover.mode === "edit"
              ? (links.find((l) => l.id === linkPopover.linkId)?.url ?? "")
              : ""
          }
          label={
            linkPopover.mode === "edit"
              ? (links.find((l) => l.id === linkPopover.linkId)?.label ?? "")
              : text.slice(linkPopover.selStart, linkPopover.selEnd).trim().replace(/^@/, "")
          }
          onConfirm={handlePopoverConfirm}
          onUnlink={linkPopover.mode === "edit" ? handlePopoverUnlink : undefined}
          onOpen={linkPopover.mode === "edit" ? handlePopoverOpen : undefined}
          onCancel={handlePopoverCancel}
        />
      )}
      {linkPopover === null &&
        hoveredLinkId !== null &&
        (() => {
          const hovered = links.find((l) => l.id === hoveredLinkId);
          if (!hovered) return null;
          return (
            <div
              role="tooltip"
              className="pointer-events-none absolute bottom-full left-0 z-20 mb-1 max-w-full truncate rounded border border-line-strong bg-raised px-2 py-1 text-xs text-fg shadow-lg"
            >
              {hovered.url}
            </div>
          );
        })()}
      {(blockedReason ?? commandBlocked) !== null && (
        // 明确拒绝必须可见：命令没执行、稿也没清，用户唯一能知道原因的途径
        // 就是这一行（spec §5.3「错误、未确定提交、关闭冲突和权限不足属于操作
        // 反馈，在现有消息/错误位置按需显示，无事件时不占位」）。
        <p role="status" className="mb-2 px-1 text-xs text-amber-600">
          {blockedReason ?? commandBlocked}
        </p>
      )}
      {/*
       * 输入卡片：整卡承载边框、圆角与底色，聚焦（textarea 或卡内任意控件）时整卡高亮。
       * 边框从 textarea 搬到卡片上——这样"输入的地方"是一个整体，而不是一块输入框加
       * 一列散在框外的控件。
       */}
      <div
        ref={cardRef}
        data-drop-active={dropActive ? "" : undefined}
        className={
          `composer-card-surface rounded-2xl border border-line bg-surface transition-colors focus-within:border-line-strong` +
          (dropActive ? " ring-2 ring-blue-500" : "")
        }
        data-testid="composer-card"
      >
        <QuoteChips
          quotes={quotes}
          activeQuoteId={activeQuoteId}
          onSelect={onSelectQuote}
          onRemove={onRemoveQuote}
        />
        <AttachmentChips
          attachments={attachments}
          onRemove={onRemoveAttachment}
          threadId={threadId}
          call={call}
          // 输入框上方的 chip 恒为待发：路径是 OS dialog 的绝对路径，`image/read`
          // 读不回来是预期内的，缩略图走中性占位（见 `AttachmentThumb` 的限制说明）。
          pending
        />
        {/*
         * 卡片内**恒为竖排**：textarea 在上，工具栏是它下面满宽的一行。
         * 不能用 `flex items-end gap-2`（旧布局的两列并排）——那样工具栏只占自身内容宽，
         * `justify-between` 便无空间可分配，「附加文件」会被挤到右端（实测：并排时距卡
         * 左缘 924px，竖排时 13px）。jsdom 断的是类名而非几何，故这条靠结构契约守住。
         */}
        <div className="relative flex flex-col">
          {links.length > 0 && (
            <div
              ref={mirrorRef}
              aria-hidden="true"
              data-testid="composer-mirror"
              className={`pointer-events-none absolute left-0 right-0 top-0 overflow-hidden whitespace-pre-wrap break-words text-sm text-fg ${
                isHome ? "px-4 pt-3.5 pb-1" : "px-3.5 pt-2.5 pb-1"
              }`}
            >
              {renderMirrorContent(text, links)}
              {"\u200b"}
            </div>
          )}
          <textarea
            ref={inputRef}
            value={text}
            onChange={(e) => {
              const next = e.target.value;
              setCommandBlocked(null);
              // IME composition: let the composition finish and reconcile once at
              // compositionend, so offsets are never rewritten mid-composition.
              if (ime.composing.current || compositionRef.current !== null) {
                onDraftChange(next);
                setPopupOpen((!turnActive || !isSideView) && /^\/[^\s/]*$/.test(next.trim()));
                return;
              }
              const prevLinks = linksRef.current;
              const nextLinks =
                prevLinks.length > 0
                  ? reconcileLinksAfterTextChange(valueRef.current, next, prevLinks)
                  : [];
              emitDraftState(next, nextLinks);
              // Re-arm the popup whenever the text still looks like a command name.
              // Main-session turns accept mid-turn input on both desktop and mobile;
              // running side sessions remain Stop-only, so their popup stays shut.
              setPopupOpen((!turnActive || !isSideView) && /^\/[^\s/]*$/.test(next.trim()));
            }}
            onPaste={handlePaste}
            onCompositionStart={() => {
              compositionRef.current = {
                text: valueRef.current,
                links: linksRef.current.map((l) => ({ ...l })),
              };
              ime.onCompositionStart();
            }}
            onCompositionEnd={(e) => {
              finishComposition(e.currentTarget.value);
            }}
            onBlur={(e) => {
              if (compositionRef.current !== null) {
                finishComposition(e.currentTarget.value);
              }
              ime.resetComposition();
              compositionRef.current = null;
            }}
            onSelect={(e) => {
              const el = e.currentTarget;
              if (!ime.composing.current && compositionRef.current === null) {
                const norm = normalizeSelectionForLinks(
                  el.selectionStart,
                  el.selectionEnd,
                  linksRef.current,
                );
                if (norm.start !== el.selectionStart || norm.end !== el.selectionEnd) {
                  el.setSelectionRange(norm.start, norm.end);
                }
              }
              onCaretChange?.(el.selectionStart);
            }}
            onClick={(e) => {
              onCaretChange?.(e.currentTarget.selectionStart);
              if (!inlineLinksEnabled) return;
              if (ime.composing.current || compositionRef.current !== null) return;
              if (e.currentTarget.selectionStart !== e.currentTarget.selectionEnd) return;
              const hit = linkAtPoint(e.clientX, e.clientY);
              if (hit) {
                setHoveredLinkId(null);
                setLinkPopover({
                  mode: "edit",
                  linkId: hit.id,
                  selStart: e.currentTarget.selectionStart,
                  selEnd: e.currentTarget.selectionEnd,
                });
              }
            }}
            onMouseMove={(e) => {
              if (!inlineLinksEnabled) return;
              if (linksRef.current.length === 0) return;
              const hit = linkAtPoint(e.clientX, e.clientY);
              setHoveredLinkId(hit ? hit.id : null);
            }}
            onMouseLeave={() => setHoveredLinkId(null)}
            onScroll={(e) => {
              const mirror = mirrorRef.current;
              if (!mirror) return;
              mirror.scrollTop = e.currentTarget.scrollTop;
              mirror.scrollLeft = e.currentTarget.scrollLeft;
            }}
            onKeyUp={(e) => onCaretChange?.(e.currentTarget.selectionStart)}
            onKeyDown={(e) => {
              if (isImeEnter(e, ime.composing.current)) return;
              if (showPopup && options.length > 0) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setSelected((i) => (i + 1) % options.length);
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setSelected((i) => (i - 1 + options.length) % options.length);
                  return;
                }
                if (e.key === "Tab") {
                  e.preventDefault();
                  const picked = options[Math.min(selected, options.length - 1)];
                  onDraftChange(`/${picked.name} `);
                  setPopupOpen(false);
                  inputRef.current?.focus();
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setPopupOpen(false);
                  return;
                }
                if (e.key === "Enter" && !e.shiftKey && !isMobile) {
                  e.preventDefault();
                  handleSendClick();
                  return;
                }
                return; // 弹窗开启时吞掉其余按键,不作文本处理
              }
              if (e.key === "Escape" && popupOpen) {
                e.preventDefault();
                setPopupOpen(false);
                return;
              }
              const composing =
                ime.composing.current ||
                e.nativeEvent.isComposing ||
                compositionRef.current !== null;
              if (!composing) {
                const el = e.currentTarget;
                const mod = e.metaKey || e.ctrlKey;
                const key = e.key.toLowerCase();
                if (mod && key === "k" && inlineLinksEnabled) {
                  e.preventDefault();
                  handleLinkShortcut(el);
                  return;
                }
                if (mod && key === "z") {
                  const ok = e.shiftKey ? applyRedo() : applyUndo();
                  if (ok) {
                    e.preventDefault();
                    return;
                  }
                }
                if (e.ctrlKey && !e.metaKey && key === "y") {
                  if (applyRedo()) {
                    e.preventDefault();
                    return;
                  }
                }
                if (
                  !e.altKey &&
                  !e.metaKey &&
                  !e.ctrlKey &&
                  (e.key === "ArrowLeft" || e.key === "ArrowRight") &&
                  el.selectionStart === el.selectionEnd
                ) {
                  const caret = el.selectionStart;
                  if (e.key === "ArrowLeft") {
                    const next = stepCursorLeft(caret, linksRef.current);
                    if (next !== Math.max(0, caret - 1)) {
                      e.preventDefault();
                      restoreSelection({ start: next, end: next });
                      onCaretChange?.(next);
                      return;
                    }
                  } else {
                    const next = Math.min(
                      valueRef.current.length,
                      stepCursorRight(caret, linksRef.current),
                    );
                    if (next !== Math.min(valueRef.current.length, caret + 1)) {
                      e.preventDefault();
                      restoreSelection({ start: next, end: next });
                      onCaretChange?.(next);
                      return;
                    }
                  }
                }
                if (e.key === "Backspace" || e.key === "Delete") {
                  const edit =
                    e.key === "Backspace"
                      ? deleteBackwardAtomic(
                          valueRef.current,
                          linksRef.current,
                          el.selectionStart,
                          el.selectionEnd,
                        )
                      : deleteForwardAtomic(
                          valueRef.current,
                          linksRef.current,
                          el.selectionStart,
                          el.selectionEnd,
                        );
                  if (edit) {
                    e.preventDefault();
                    undoRef.current.push(snapshotCurrent());
                    applyEditResult(edit);
                    return;
                  }
                }
              }
              if (e.key === "Enter" && !e.shiftKey && !isMobile) {
                // Confirming a candidate with Enter is the IME's key, not the user's:
                // let the composition land in the box and wait for the next Enter.
                e.preventDefault();
                handleSendClick();
              }
            }}
            // Active turns stay editable. Only an in-flight submission or the
            // parent availability guard disables the textarea.
            // 不用 `sending` 冻结文本区：一次提交还在路上时用户必须仍能编辑、
            // 打 `/back`、点 Stop。重复发送由 `takeLock` 按会话身份拦住。
            disabled={disabled}
            rows={3}
            placeholder={
              isSideView
                ? isMobile
                  ? t("input.placeholder.sideMobile")
                  : t("input.placeholder.sideDesktop")
                : isMobile
                  ? t("input.placeholder.mobile")
                  : t("input.placeholder.desktop")
            }
            // 无边框、透明底的文本区：边框与聚焦指示都归卡片（见上）。卡片内是竖排，
            // 故 textarea 直接占满整行；宽度由 `w-full` 决定，不再需要 `flex-1` / `max-md:*`。
            // placeholder 用 `fg-faint/60` 降一级灰度：`--fg-faint` 为满足全底色 WCAG 4.5:1
            // 在 `bg-surface` 上偏深，叠 60% 透明度后在深/浅主题下都呈现柔和的占位灰且仍清晰可辨。
            className={`min-w-0 w-full resize-none bg-transparent text-sm placeholder:text-fg-faint/60 focus:outline-none disabled:opacity-50 ${
              links.length > 0
                ? "text-transparent caret-fg selection:bg-accent-soft-hover"
                : "text-fg"
            } ${isHome ? "px-4 pt-3.5 pb-1" : "px-3.5 pt-2.5 pb-1"}`}
          />
          {/*
           * 手机端工具栏：**两行**——第一行「附加文件」，第二行 Mode / 模型 / Send，
           * 其中 Send 贴右缘（`max-md:ml-auto`，见下）。桌面端不匹配任何 `max-md:`，
           * 常规宽度下仍是「附加文件靠左、mode 组靠右」的一行；但右侧详情栏拖宽会把
           * 主列挤窄（视口仍 ≥ 768px，`max-md:` 不生效），故工具栏与右组**无条件**带
           * `flex-wrap`/`min-w-0`/`max-w-full`，附加文件与 Stop 带 `shrink-0`，让按钮
           * 换行而不是冲出输入卡片。
           *
           * 为什么不能给整组 `max-md:justify-end`：这三颗控件都有「不可压缩」的内容
           * ——模型名可长到 `max-w-[16rem]`（256px）、Send 是 `px-4` 的实心按钮——而
           * ModeChip 恰好是这一行**最左**的元素。`justify-end` 会让溢出的空白从右侧
           * 「吸」走，把最左那颗（ModeChip）连同它 `left-0` 的下拉一起**推出屏幕左
           * 边界**，用户根本点不到模式；`start` 对齐则让溢出只落在右侧。所以右对齐落在
           * 单颗 Send 上（`ml-auto`），而不是整组。承载 ModeChip 的那一组同时开
           * `max-md:flex-wrap` + `max-md:min-w-0` + `max-md:basis-full`（见下）：整组
           * 独占第二行，其最小内容宽不再撑破屏幕，模型名也被单独收紧到 8rem
           * （`ModelPicker` 的 `max-md:max-w-[8rem]`），使这三件在窄屏同一行放得下。
           * 窄桌面主列（`@container/main`）用镜像的 `@max-[480px]/main:` 变体承担同一套
           * 换行规则：视口仍是桌面宽度时 `max-md:` 不会命中。
           */}
          <div
            data-composer-toolbar
            className={`flex min-w-0 flex-wrap items-center justify-between gap-2 max-md:flex-wrap max-md:justify-start @max-[480px]/main:flex-wrap @max-[480px]/main:justify-start ${
              isHome ? "px-3.5 pb-3" : "px-3 pb-2.5"
            }`}
          >
            <button
              type="button"
              // 回形针图标按钮：可访问名与 tooltip 取 `input.attach`（测试锚点）；
              // 可见文字改成 `sr-only` 保留，既去掉文字边框的拥挤感，又让
              // `getByText("附加文件")`（App 侧用例）与读屏都能拿到标签。
              //
              // 文档与图片共用这一个入口：一次选择里可以混选，父级按扩展名分流（两个
              // 白名单互斥）。合并的是「入口」，不是「预检」——各自的上限与协议形态
              // 在 App 与发送端照旧。
              aria-label={t("input.attach")}
              title={t("input.attach")}
              className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-fg-subtle hover:bg-raised/70 hover:text-fg disabled:opacity-50"
              onClick={onPickAttachments}
              disabled={disabled}
            >
              <svg
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.5}
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
                className="h-[15px] w-[15px]"
              >
                <path d="M10.5 4.5 5.3 9.7a2 2 0 0 0 2.83 2.83l5.2-5.2a3.25 3.25 0 0 0-4.6-4.6L3.6 7.8a4.5 4.5 0 0 0 6.36 6.36l4.2-4.2" />
              </svg>
              <span className="sr-only">{t("input.attach")}</span>
            </button>
            <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2 max-md:ml-0 max-md:basis-full max-md:min-w-0 max-md:flex-wrap max-md:justify-start @max-[480px]/main:ml-0 @max-[480px]/main:basis-full @max-[480px]/main:min-w-0 @max-[480px]/main:flex-wrap @max-[480px]/main:justify-start">
              <ModeChip mode={mode} onChange={onModeChange} disabled={mode === null} />
              {modelPicker}
              {/*
               * 主动作槽位（桌面与手机统一）：
               * 1. 旁支运行中 → Stop（旁支不插话、不排队；spec §4.2）。
               * 2. 主视图运行中，且策略判 `stop` → Stop：桌面为空稿/纯空格且无附件，
               *    手机另含「有待发附件」（运行中不允许带附件插话，不能把唯一的
               *    Stop 换成必失败的 Send）。
               * 3. 手机端且有一条可执行旁支命令 → 「执行命令」（`/btw ...`、`/back`
               *    都走这里；不能靠前缀 `/b` 绕过）。
               * 4. 其余情况 → Send（主会话运行中有有效输入即切换为 Send，走
               *    turn/interject；发送清稿或删空后自动切回 Stop）。
               */}
              {showStop ? (
                stopButton
              ) : isMobile && hasSideCommand ? (
                <button
                  type="button"
                  onClick={handleSendClick}
                  disabled={disabled || compacting}
                  className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50 max-md:ml-auto"
                >
                  {t("input.runCommand")}
                </button>
              ) : (
                sendButton
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
