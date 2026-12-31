import { useI18n } from "../lib/i18n";

export interface ScrollDistanceMetrics {
  scrollHeight: number;
  clientHeight: number;
  scrollTop: number;
  itemCount: number;
}

/**
 * 判断是否显示右下角「回到底部」悬浮按钮：
 * 当会话非空、容器高度有效，且距底部距离 >= 1 个视口高度时显示。
 */
export function shouldShowScrollToBottom({
  scrollHeight,
  clientHeight,
  scrollTop,
  itemCount,
}: ScrollDistanceMetrics): boolean {
  if (itemCount <= 0 || clientHeight <= 0) return false;
  const distanceFromBottom = Math.max(0, scrollHeight - clientHeight - scrollTop);
  return distanceFromBottom >= clientHeight;
}

export interface ScrollToBottomButtonProps {
  visible: boolean;
  onClick: () => void;
}

/**
 * 会话区右下角悬浮「回到底部」圆形按钮。
 * 浅色主题呈现纯白圆底 + 柔和投影 + 深色双向下箭头；深色主题适配深色浮层风格。
 */
export function ScrollToBottomButton({ visible, onClick }: ScrollToBottomButtonProps) {
  const { t } = useI18n();
  if (!visible) return null;

  const label = t("chat.scrollToBottom");

  return (
    <button
      type="button"
      data-testid="scroll-to-bottom-button"
      aria-label={label}
      title={label}
      onClick={onClick}
      className="scroll-bottom-btn absolute right-5 bottom-4 z-10 inline-flex h-10 w-10 cursor-pointer items-center justify-center rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-solid)] focus-visible:ring-offset-2 focus-visible:ring-offset-surface @max-[480px]/main:right-3 @max-[480px]/main:bottom-3 @max-[480px]/main:h-8 @max-[480px]/main:w-8"
    >
      <svg
        viewBox="0 0 20 20"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.9}
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
        className="h-[18px] w-[18px]"
      >
        <path d="M5.5 6.5L10 11L14.5 6.5" />
        <path d="M5.5 11.5L10 16L14.5 11.5" />
      </svg>
    </button>
  );
}
