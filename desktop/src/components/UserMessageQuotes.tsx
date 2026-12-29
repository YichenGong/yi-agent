import type { TextQuote } from "../lib/generated/TextQuote";

/**
 * 用户消息气泡里的引用列表：每条引用显示原文片段，带批注时在下方显示批注。
 *
 * 点击整条引用回调 `onSelect(quote)`（宿主据此定位回原文高亮）。引用是从
 * 已发送消息里带上的（服务端回显），所以可选的 `prefix`/`suffix`/`comment`
 * 都可能是 `null` 或缺省，这里只渲染确实存在的部分。
 *
 * 没有任何引用时返回 `null`（不占位）。
 */
export function UserMessageQuotes({
  quotes,
  onSelect,
}: {
  quotes: TextQuote[];
  onSelect: (quote: TextQuote) => void;
}) {
  if (quotes.length === 0) return null;
  return (
    <div data-testid="user-message-quotes" className="mb-2 flex flex-col gap-1.5">
      {quotes.map((q) => {
        const comment = q.comment && q.comment.trim() !== "" ? q.comment : null;
        return (
          <button
            key={q.id}
            type="button"
            onClick={() => onSelect(q)}
            className="flex w-full flex-col items-start gap-1 rounded-lg border-l-2 border-quote-highlight-active-border bg-quote-highlight-bg/70 px-2.5 py-1.5 text-left text-xs text-fg transition-colors hover:bg-quote-highlight-active-bg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            <span className="line-clamp-3 whitespace-pre-wrap break-words text-fg-muted">
              {q.text}
            </span>
            {comment !== null ? (
              <span
                data-testid="user-message-quote-comment"
                className="whitespace-pre-wrap break-words text-[11px] font-medium text-fg"
              >
                {comment}
              </span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}
