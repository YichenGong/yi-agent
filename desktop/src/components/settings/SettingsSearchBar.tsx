import {
  useCallback,
  useEffect,
  useRef,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactElement,
  type RefObject,
  type TouchEvent as ReactTouchEvent,
  type WheelEvent as ReactWheelEvent,
} from "react";
import { useI18n } from "../../lib/i18n";
import { CloseIcon } from "./SettingsIcons";

/** 纵向累计位移达到此值才触发展开 / 收起，避免轻触滚动误开搜索框。 */
export const PULL_DOWN_THRESHOLD_PX = 36;
/** 滚轮累计器空闲多久后归零。 */
export const PULL_IDLE_RESET_MS = 250;

export interface UsePullDownSearchOptions {
  /** 搜索框当前是否展开。 */
  open: boolean;
  /** 当前查询串；非空时禁止用下拉手势收起搜索框。 */
  query: string;
  /** 请求展开 / 收起搜索框。 */
  onOpenChange: (next: boolean) => void;
  /** 触发阈值（px），默认 `PULL_DOWN_THRESHOLD_PX`。 */
  thresholdPx?: number;
}

export interface PullDownSearchHandlers {
  onWheel: (e: ReactWheelEvent<HTMLElement>) => void;
  onTouchStart: (e: ReactTouchEvent<HTMLElement>) => void;
  onTouchMove: (e: ReactTouchEvent<HTMLElement>) => void;
  onTouchEnd: () => void;
}

/**
 * 把「在滚动容器顶部继续上滚 / 手指下拉」翻译成搜索框展开与收起的手势钩子。
 *
 * 只读取 `e.currentTarget.scrollTop`，因此可直接摊到任意滚动容器上，
 * 不需要额外的 ref 或外层状态。
 */
export function usePullDownSearch({
  open,
  query,
  onOpenChange,
  thresholdPx = PULL_DOWN_THRESHOLD_PX,
}: UsePullDownSearchOptions): PullDownSearchHandlers {
  /** 同方向连续滚轮的累计位移；换向即归零。 */
  const wheelAccumRef = useRef(0);
  /** 上一次滚轮方向：-1 向上（下拉），1 向下（上推），0 未开始。 */
  const wheelDirRef = useRef<-1 | 0 | 1>(0);
  const idleTimerRef = useRef<number | null>(null);
  /** 手指落点 Y；null 表示当前没有进行中的下拉手势。 */
  const touchStartYRef = useRef<number | null>(null);

  const clearIdleTimer = useCallback(() => {
    if (idleTimerRef.current !== null) {
      window.clearTimeout(idleTimerRef.current);
      idleTimerRef.current = null;
    }
  }, []);

  const resetWheel = useCallback(() => {
    wheelAccumRef.current = 0;
    wheelDirRef.current = 0;
    clearIdleTimer();
  }, [clearIdleTimer]);

  const armIdleReset = useCallback(() => {
    clearIdleTimer();
    idleTimerRef.current = window.setTimeout(() => {
      idleTimerRef.current = null;
      wheelAccumRef.current = 0;
      wheelDirRef.current = 0;
    }, PULL_IDLE_RESET_MS);
  }, [clearIdleTimer]);

  useEffect(() => clearIdleTimer, [clearIdleTimer]);

  const onWheel = useCallback(
    (e: ReactWheelEvent<HTMLElement>) => {
      // 只在容器顶部接管手势；容器本身可滚动时不抢滚动。
      if (e.currentTarget.scrollTop > 0) {
        resetWheel();
        return;
      }
      if (e.deltaY === 0) return;

      const dir: -1 | 1 = e.deltaY < 0 ? -1 : 1;
      if (wheelDirRef.current !== dir) {
        wheelDirRef.current = dir;
        wheelAccumRef.current = 0;
      }

      if (dir === -1) {
        // 向上滚 = 下拉展开。
        if (open) {
          wheelAccumRef.current = 0;
          return;
        }
        wheelAccumRef.current += Math.abs(e.deltaY);
        if (wheelAccumRef.current >= thresholdPx) {
          wheelAccumRef.current = 0;
          onOpenChange(true);
        }
      } else {
        // 向下滚 = 上推收起，但查询非空时不收起。
        if (!open || query.trim() !== "") {
          wheelAccumRef.current = 0;
          return;
        }
        wheelAccumRef.current += e.deltaY;
        if (wheelAccumRef.current >= thresholdPx) {
          wheelAccumRef.current = 0;
          onOpenChange(false);
        }
      }
      armIdleReset();
    },
    [armIdleReset, onOpenChange, open, query, resetWheel, thresholdPx],
  );

  const onTouchStart = useCallback((e: ReactTouchEvent<HTMLElement>) => {
    if (e.currentTarget.scrollTop > 0) {
      touchStartYRef.current = null;
      return;
    }
    const touch = e.touches[0];
    touchStartYRef.current = touch ? touch.clientY : null;
  }, []);

  const onTouchMove = useCallback(
    (e: ReactTouchEvent<HTMLElement>) => {
      const startY = touchStartYRef.current;
      if (startY === null) return;
      if (e.currentTarget.scrollTop > 0) {
        touchStartYRef.current = null;
        return;
      }
      const touch = e.touches[0];
      if (!touch) return;
      // 手指向下移动（clientY 增大）即下拉。
      if (touch.clientY - startY >= thresholdPx) {
        touchStartYRef.current = null;
        if (!open) onOpenChange(true);
      }
    },
    [onOpenChange, open, thresholdPx],
  );

  const onTouchEnd = useCallback(() => {
    touchStartYRef.current = null;
  }, []);

  return { onWheel, onTouchStart, onTouchMove, onTouchEnd };
}

export interface SettingsSearchBarProps {
  open: boolean;
  query: string;
  onQueryChange: (next: string) => void;
  onClose: () => void;
  inputRef: RefObject<HTMLInputElement | null>;
  onKeyDown?: (e: ReactKeyboardEvent<HTMLInputElement>) => void;
  activeDescendantId?: string;
  isMobile?: boolean;
}

function SearchGlyph({ className = "h-3.5 w-3.5" }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.4}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
      className={className}
    >
      <circle cx="7" cy="7" r="4.2" />
      <path d="M10.2 10.2L13.5 13.5" />
    </svg>
  );
}

/**
 * Apple 风格的下拉搜索条。收起时整体折叠为零高度（`max-h-0 opacity-0`）且不渲染
 * 输入框，因此既不占视觉空间，也不会进入无障碍树或抢走 tab 焦点。
 */
export function SettingsSearchBar({
  open,
  query,
  onQueryChange,
  onClose,
  inputRef,
  onKeyDown,
  activeDescendantId,
  isMobile = false,
}: SettingsSearchBarProps): ReactElement {
  const { t } = useI18n();

  // 展开时自动聚焦输入框；收起时 input 已卸载，无需处理。
  useEffect(() => {
    if (!open) return;
    inputRef.current?.focus();
  }, [inputRef, open]);

  const controlSize = isMobile ? "min-h-11 min-w-11" : "h-7 w-7";
  const rowSize = isMobile ? "min-h-11" : "min-h-9";

  return (
    <div
      data-settings-search-bar=""
      data-open={open ? "true" : "false"}
      aria-hidden={!open}
      className={`overflow-hidden transition-[max-height,opacity] duration-200 ease-out ${
        open
          ? "max-h-16 opacity-100"
          : "pointer-events-none max-h-0 opacity-0"
      }`}
    >
      {open && (
        <div className={`flex items-center gap-1.5 px-2 py-1.5 ${rowSize}`}>
          <div className="relative flex min-w-0 flex-1 items-center">
            <span className="pointer-events-none absolute left-2.5 flex items-center text-fg-subtle">
              <SearchGlyph />
            </span>
            <input
              ref={inputRef}
              type="search"
              role="searchbox"
              value={query}
              onChange={(e) => onQueryChange(e.target.value)}
              onKeyDown={onKeyDown}
              aria-label={t("settings.search.ariaLabel")}
              placeholder={t("settings.search.placeholder")}
              aria-activedescendant={activeDescendantId}
              autoComplete="off"
              spellCheck={false}
              className={`w-full min-w-0 rounded-full border border-line bg-raised/60 pl-8 pr-8 text-xs text-fg placeholder:text-fg-subtle transition-colors focus:border-line-strong focus:outline-none focus:ring-2 focus:ring-fg-muted/20 [&::-webkit-search-cancel-button]:hidden ${
                isMobile ? "min-h-11 py-2" : "py-1"
              }`}
            />
            {query !== "" && (
              <button
                type="button"
                onClick={() => onQueryChange("")}
                aria-label={t("settings.search.clear")}
                title={t("settings.search.clear")}
                className={`absolute right-0.5 top-1/2 flex -translate-y-1/2 ${controlSize} items-center justify-center rounded-full text-fg-subtle transition-colors hover:bg-raised hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40`}
              >
                <CloseIcon className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
          <button
            type="button"
            onClick={onClose}
            className={`flex shrink-0 ${rowSize} items-center justify-center rounded-lg px-2 text-xs font-medium text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40`}
          >
            {t("settings.search.cancel")}
          </button>
        </div>
      )}
    </div>
  );
}
