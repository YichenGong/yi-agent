import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";

/** 原文高亮矩形的包围盒（`Range.getBoundingClientRect()` 的子集）。 */
export type QuoteCommentAnchorRect = Pick<
  DOMRect,
  "top" | "bottom" | "left" | "width" | "height"
>;

export interface QuoteCommentPopoverProps {
  /** 原文选区在视口中的包围盒（高亮矩形）。 */
  anchorRect: QuoteCommentAnchorRect;
  /** 正在批注的原文摘录（顶部单行截断展示）。 */
  excerpt: string;
  /** 已保存的批注；打开时回填到输入框。 */
  initialComment?: string;
  /** 原文不在当前视图（已 `/compact` 或未加载）时展示的提示条。 */
  sourceUnavailable?: boolean;
  /** 保存：去空白后的批注，空白归一为 `undefined`（允许清空评论）。 */
  onSave: (comment: string | undefined) => void;
  /** 取消 / Esc / 点击浮层外部：放弃未保存草稿，保留引用附件。 */
  onCancel: () => void;
  /** 移除该引用附件。 */
  onDelete: () => void;
}

/** 浮层与选区之间的间距。 */
const GAP = 8;
/** 浮层与视口边缘的最小留白。 */
const EDGE = 12;
/** jsdom 下 `getBoundingClientRect()` 全为 0，测量失败时用这组近似尺寸算位置。 */
const FALLBACK_WIDTH = 320;
const FALLBACK_HEIGHT = 160;

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

/**
 * 原文旁的可选批注编辑浮层。
 *
 * 锚定在高亮矩形的右侧；右侧空间不足时翻到选区下方并水平居中钳制在视口内。
 * 纯展示组件：待发引用与 `comment` 的写回由父级完成。保存时空白归一为
 * `undefined`（清空评论变回纯引用）；取消保留引用附件及其上一次已保存的批注。
 */
export function QuoteCommentPopover({
  anchorRect,
  excerpt,
  initialComment = "",
  sourceUnavailable = false,
  onSave,
  onCancel,
  onDelete,
}: QuoteCommentPopoverProps) {
  const { t } = useI18n();
  const rootRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const [value, setValue] = useState(initialComment);
  // 键盘快捷键监听挂在 document 上，用 ref 读最新输入，避免一次输入后
  // 监听器闭包仍是旧值（效果只在回调身份变化时重挂）。
  const valueRef = useRef(initialComment);
  const [size, setSize] = useState({ width: FALLBACK_WIDTH, height: FALLBACK_HEIGHT });
  const [viewport, setViewport] = useState(() => ({
    width: window.innerWidth,
    height: window.innerHeight,
  }));

  // 草稿只在挂载时用 initialComment 播种一次是不够的：父级切换到另一条引用
  // （Task 7 的编辑流）时必须跟着重置草稿，否则会带着上一条的脏输入。
  useEffect(() => {
    setValue(initialComment);
    valueRef.current = initialComment;
  }, [initialComment]);

  useEffect(() => {
    textareaRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) {
      setSize((prev) =>
        prev.width === rect.width && prev.height === rect.height
          ? prev
          : { width: rect.width, height: rect.height },
      );
    }
  }, []);

  useEffect(() => {
    const onResize = () =>
      setViewport({ width: window.innerWidth, height: window.innerHeight });
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  const save = useCallback(() => {
    const trimmed = valueRef.current.trim();
    onSave(trimmed.length > 0 ? trimmed : undefined);
  }, [onSave]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onCancel();
        return;
      }
      if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
        // 输入法确认候选词的 Enter（macOS WebKit 会把它重建成 keyCode 229 且
        // isComposing 已为 false）不能触发保存。
        if (e.isComposing || e.keyCode === 229) return;
        e.preventDefault();
        save();
      }
    };
    const onMouseDown = (e: MouseEvent) => {
      const root = rootRef.current;
      if (root && !root.contains(e.target as Node)) onCancel();
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onMouseDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onMouseDown);
    };
  }, [onCancel, save]);

  const rightLeft = anchorRect.left + anchorRect.width + GAP;
  const fitsRight = rightLeft + size.width <= viewport.width - EDGE;
  const placement = fitsRight ? "right" : "below";
  const left = fitsRight
    ? Math.max(EDGE, rightLeft)
    : clamp(
        anchorRect.left + anchorRect.width / 2 - size.width / 2,
        EDGE,
        viewport.width - size.width - EDGE,
      );
  const top = fitsRight
    ? clamp(anchorRect.top, EDGE, viewport.height - size.height - EDGE)
    : clamp(
        anchorRect.bottom + GAP,
        EDGE,
        viewport.height - size.height - EDGE,
      );

  return (
    <div
      ref={rootRef}
      data-testid="quote-comment-popover"
      data-placement={placement}
      role="dialog"
      aria-label={excerpt}
      className="fixed z-50 flex w-80 max-w-[calc(100vw-24px)] flex-col gap-2 rounded-lg border border-line-strong bg-surface p-3 text-fg shadow-lg"
      style={{ left: `${left}px`, top: `${top}px` }}
    >
      {sourceUnavailable ? (
        <div
          role="status"
          data-testid="quote-comment-source-unavailable"
          className="rounded-md border border-line bg-quote-highlight-bg px-2 py-1 text-xs text-fg-muted"
        >
          {t("chat.quote.sourceUnavailable")}
        </div>
      ) : null}
      <div className="flex items-start gap-2">
        <span
          aria-hidden="true"
          className="mt-0.5 h-4 w-0.5 shrink-0 rounded-full bg-quote-highlight-active-border"
        />
        <div
          data-testid="quote-comment-excerpt"
          title={excerpt}
          className="min-w-0 flex-1 truncate text-xs text-fg-muted"
        >
          {excerpt}
        </div>
      </div>
      <textarea
        ref={textareaRef}
        value={value}
        rows={3}
        placeholder={t("chat.quote.commentPlaceholder")}
        aria-label={t("chat.quote.commentPlaceholder")}
        onChange={(e) => {
          valueRef.current = e.target.value;
          setValue(e.target.value);
        }}
        className="w-full resize-y rounded-md border border-line bg-panel px-2 py-1.5 text-sm text-fg placeholder:text-fg-faint/60 focus:border-fg-subtle focus:outline-none"
      />
      <div className="flex items-center gap-2">
        <button
          type="button"
          aria-label={t("chat.quote.delete")}
          onClick={onDelete}
          className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md border border-line-strong bg-surface text-fg-muted transition-colors hover:border-fg-subtle hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
        >
          <svg
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth={1.4}
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            className="h-3.5 w-3.5"
          >
            <path d="M3 4.5h10M6.5 4.5V3.2c0-.4.3-.7.7-.7h1.6c.4 0 .7.3.7.7v1.3M4.3 4.5l.6 8.2c0 .4.4.8.8.8h4.6c.4 0 .8-.4.8-.8l.6-8.2M6.6 7v4M9.4 7v4" />
          </svg>
        </button>
        <div className="ml-auto flex items-center gap-1.5">
          <button
            type="button"
            onClick={onCancel}
            className="rounded-md border border-line-strong px-2.5 py-1 text-xs text-fg-muted transition-colors hover:bg-panel hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            {t("chat.quote.cancel")}
          </button>
          <button
            type="button"
            onClick={save}
            className="rounded-md bg-blue-600 px-2.5 py-1 text-xs font-medium text-white transition-colors hover:bg-blue-500 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            {t("chat.quote.save")}
          </button>
        </div>
      </div>
    </div>
  );
}
