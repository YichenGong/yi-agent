import { useState } from "react";
import { useI18n } from "../lib/i18n";

export interface SessionErrorBannerProps {
  /** 要展示的错误文本；为 null / 空串时不渲染。 */
  message: string | null;
  /** 可选关闭回调：用户点关闭后清除当前错误提示。 */
  onDismiss?: () => void;
}

/**
 * 会话错误提示条，固定停靠在输入卡片正上方（不混入聊天记录滚动流）。
 *
 * 设计要点：
 * - 与输入区同宽、贴合输入区上缘，无论当前是否在顶部/中间翻阅历史，错误都立即可见；
 * - 语义色同时适配深色与浅色主题（避免 `text-red-300` 在浅色底上失读）；
 * - 长错误信息（如后端结构化错误）自动换行且限高可滚，提供可关闭按钮，避免把输入区顶出视口。
 */
export function SessionErrorBanner({ message, onDismiss }: SessionErrorBannerProps) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);

  if (!message) return null;

  const handleCopy = () => {
    if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) return;
    void navigator.clipboard.writeText(message).then(
      () => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1500);
      },
      () => {},
    );
  };

  return (
    <div
      data-testid="session-error-banner"
      aria-live="assertive"
      // 不再画 `bg-panel` 色带与 `border-t`：输入卡改成浮在 `bg-surface` 上的圆角
      // 卡片后，整条色带会比卡片更宽、更像一条隔断，与两侧的新壳层不搭。
      className="shrink-0 px-3 pt-2.5"
    >
      <div className="flex items-start gap-2.5 rounded-lg border border-red-500/35 bg-red-500/10 px-3 py-2 text-xs leading-relaxed text-[var(--trace-danger)]">
        <span
          aria-hidden="true"
          className="mt-1 size-1.5 shrink-0 rounded-full bg-[var(--trace-danger)]"
        />
        <div className="min-w-0 flex-1 max-h-24 overflow-y-auto whitespace-pre-wrap break-words font-normal">
          {message}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            onClick={handleCopy}
            className="rounded px-1.5 py-0.5 text-[11px] text-[var(--trace-danger)]/80 hover:bg-red-500/15 hover:text-[var(--trace-danger)]"
          >
            {copied ? t("chat.error.copied") : t("chat.error.copy")}
          </button>
          {onDismiss && (
            <button
              type="button"
              aria-label={t("chat.error.dismissAria")}
              onClick={onDismiss}
              className="rounded px-1.5 py-0.5 text-[11px] text-[var(--trace-danger)]/80 hover:bg-red-500/15 hover:text-[var(--trace-danger)]"
            >
              {t("chat.error.close")}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
