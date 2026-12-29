import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";

/** 选区包围盒（`Range.getBoundingClientRect()` 的子集）。 */
export type SelectionAnchorRect = Pick<
  DOMRect,
  "top" | "bottom" | "left" | "width" | "height"
>;

export interface SelectionPopoverProps {
  /** 选区在视口中的包围盒。 */
  anchorRect: SelectionAnchorRect;
  /** 当前宿主是否支持侧边聊天（不支持时禁用对应按钮，而不是隐藏）。 */
  canAskSide: boolean;
  onAddToChat: () => void;
  onAskInSideChat: () => void;
  onDismiss: () => void;
}

/** 气泡与选区之间的间距。 */
const GAP = 8;
/** 气泡与视口边缘的最小留白。 */
const EDGE = 12;
/** 距视口顶部小于该值就翻转至选区下方（给顶部留出足够空间）。 */
const FLIP_BELOW_TOP = 56;
/** jsdom 下 `getBoundingClientRect()` 全为 0，测量失败时用这组近似尺寸算位置。 */
const FALLBACK_WIDTH = 200;
const FALLBACK_HEIGHT = 36;

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

/**
 * 划词后弹出的双动作悬浮气泡。
 *
 * 锚定在选区正上方居中（距选区顶部 8px），上方空间不足时翻到下方；
 * 水平方向钳制在视口内，避免贴边裁切。纯展示组件：选区捕获、创建待发
 * 引用与打开侧边聊天都由父级完成。
 *
 * `onMouseDown` 里 `preventDefault()` 是必需的：默认的 mousedown 会先折叠
 * 浏览器原生选区，等 `onClick` 触发时父级已拿不到选区。
 */
export function SelectionPopover({
  anchorRect,
  canAskSide,
  onAddToChat,
  onAskInSideChat,
  onDismiss,
}: SelectionPopoverProps) {
  const { t } = useI18n();
  const rootRef = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: FALLBACK_WIDTH, height: FALLBACK_HEIGHT });
  const [viewport, setViewport] = useState(() => ({
    width: window.innerWidth,
    height: window.innerHeight,
  }));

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

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onDismiss();
      }
    };
    const onMouseDown = (e: MouseEvent) => {
      const root = rootRef.current;
      if (root && !root.contains(e.target as Node)) onDismiss();
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onMouseDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onMouseDown);
    };
  }, [onDismiss]);

  const below = anchorRect.top < FLIP_BELOW_TOP;
  const placement = below ? "below" : "above";
  const top = clamp(
    below ? anchorRect.bottom + GAP : anchorRect.top - size.height - GAP,
    EDGE,
    viewport.height - size.height - EDGE,
  );
  const left = clamp(
    anchorRect.left + anchorRect.width / 2 - size.width / 2,
    EDGE,
    viewport.width - size.width - EDGE,
  );

  return (
    <div
      ref={rootRef}
      data-testid="selection-popover"
      data-placement={placement}
      role="toolbar"
      // 不能用 `overflow-hidden`：它会把按钮的 focus-visible 轮廓裁掉，键盘焦点就看不见了；
      // 胶囊形状改由首尾按钮的 `rounded-l-full` / `rounded-r-full` 保持。
      className="fixed z-50 flex items-center rounded-full border border-line-strong bg-surface text-fg shadow-lg"
      style={{ left: `${left}px`, top: `${top}px` }}
      // 保住浏览器原生选区：不要让 mousedown 先把它折叠掉。
      onMouseDown={(e) => e.preventDefault()}
    >
      <button
        type="button"
        onClick={onAddToChat}
        className="inline-flex items-center gap-1.5 rounded-l-full px-3 py-1.5 text-xs font-medium text-fg transition-colors hover:bg-raised focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
      >
        <svg
          viewBox="0 0 16 16"
          fill="currentColor"
          aria-hidden="true"
          className="h-3.5 w-3.5 shrink-0"
        >
          <path d="M4.5 3C3.1 3 2 4.1 2 5.5S3.1 8 4.5 8c.4 0 .8-.1 1.1-.3-.3 1.2-1.1 2-2.3 2.5l.6 1.2C5.9 10.4 7 8.5 7 6.1 7 4.3 5.9 3 4.5 3zm7 0C10.1 3 9 4.1 9 5.5S10.1 8 11.5 8c.4 0 .8-.1 1.1-.3-.3 1.2-1.1 2-2.3 2.5l.6 1.2c2-.9 3.1-2.8 3.1-5.2C14 4.3 12.9 3 11.5 3z" />
        </svg>
        <span>{t("chat.quote.addToChat")}</span>
      </button>
      <span aria-hidden="true" className="h-4 w-px shrink-0 bg-line-strong" />
      <button
        type="button"
        disabled={!canAskSide}
        onClick={onAskInSideChat}
        className="inline-flex items-center gap-1.5 rounded-r-full px-3 py-1.5 text-xs font-medium text-fg transition-colors hover:bg-raised disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:bg-transparent focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
      >
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={1.4}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className="h-3.5 w-3.5 shrink-0"
        >
          <rect x="2" y="2.5" width="12" height="11" rx="1.5" />
          <path d="M9.5 2.5v11" />
        </svg>
        <span>{t("chat.quote.askInSideChat")}</span>
      </button>
    </div>
  );
}
