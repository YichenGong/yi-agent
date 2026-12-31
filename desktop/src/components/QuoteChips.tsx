import { useI18n } from "../lib/i18n";
import type { PendingQuote } from "../lib/textQuoteAnchor";

/** 最长展示的引用片段长度（超出截断并加省略号，全文放 title）。 */
const MAX_PREVIEW = 48;

/**
 * 引用片段的一行预览：折叠空白后截断，避免带换行的长引用把 chip 撑成好几行。
 */
function previewOf(text: string): string {
  const collapsed = text.replace(/\s+/g, " ").trim();
  if (collapsed.length <= MAX_PREVIEW) return collapsed;
  return `${collapsed.slice(0, MAX_PREVIEW - 1).trimEnd()}…`;
}

/**
 * 输入框上方待发送的引用 chip 行。
 *
 * 每段引用一个 chip：左侧引用图标 + 截断的原文预览（title 给全文），
 * 有批注时显示批注指示，右侧 `×` 移除。点击 chip 本体选中该引用
 * （`onSelect`），点 `×` 只移除（`onRemove`，且不冒泡成选中）。
 *
 * 视觉沿用 `AttachmentChips` 的约定：同一行、同一底色/边框/圆角与 `×` 按钮形态，
 * 激活态用引用高亮主题 token（`--quote-highlight-*`）区分。
 */
export function QuoteChips({
  quotes,
  activeQuoteId,
  onSelect,
  onRemove,
}: {
  quotes: PendingQuote[];
  activeQuoteId?: string | null;
  onSelect: (id: string) => void;
  onRemove: (id: string) => void;
}) {
  const { t } = useI18n();
  if (quotes.length === 0) return null;
  return (
    <div
      className="flex flex-wrap gap-2.5 border-b border-line px-3.5 pb-2.5 pt-3"
      data-testid="quote-chips"
    >
      {quotes.map((q) => {
        const active = activeQuoteId === q.id;
        const preview = previewOf(q.text);
        const hasComment = Boolean(q.comment && q.comment.trim() !== "");
        return (
          <span
            key={q.id}
            data-testid="quote-chip"
            data-active={active ? "true" : undefined}
            className={
              "inline-flex max-w-[min(18rem,100%)] items-center gap-1.5 rounded-xl border px-2 py-1.5 text-xs shadow-xs transition-colors " +
              (active
                ? "border-quote-highlight-active-border bg-quote-highlight-active-bg text-fg"
                : "border-line bg-quote-highlight-bg/70 text-fg")
            }
          >
            <button
              type="button"
              onClick={() => onSelect(q.id)}
              title={q.text}
              className="flex min-w-0 items-center gap-1.5 rounded-md text-left focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
            >
              <svg
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.5}
                strokeLinecap="round"
                aria-hidden="true"
                className="h-3 w-3 shrink-0 text-fg-subtle"
              >
                <path d="M2 2.5v7" />
                <path d="M4.5 3.5h5.5M4.5 6h5.5M4.5 8.5h3.5" />
              </svg>
              <span data-testid="quote-chip-preview" className="truncate font-medium">
                {preview}
              </span>
            </button>
            {hasComment ? (
              <span
                aria-label={t("chat.quote.withComment")}
                title={q.comment}
                className="inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-quote-highlight-active-bg text-fg-subtle"
              >
                <svg
                  viewBox="0 0 12 12"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth={1.4}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                  className="h-2.5 w-2.5"
                >
                  <path d="M2 2.5h8v5.5H5.5L3 10.5V8H2z" />
                </svg>
              </span>
            ) : null}
            <button
              type="button"
              // 逐引用定位：多个 chip 时必须说清移除的是哪一个。
              aria-label={t("chat.quote.removeChip", { preview })}
              className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-fg-subtle transition-colors hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
              onClick={(e) => {
                e.stopPropagation();
                onRemove(q.id);
              }}
            >
              <svg
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.75}
                strokeLinecap="round"
                aria-hidden="true"
                className="h-2.5 w-2.5"
              >
                <path d="M3 3l6 6M9 3l-6 6" />
              </svg>
            </button>
          </span>
        );
      })}
    </div>
  );
}
