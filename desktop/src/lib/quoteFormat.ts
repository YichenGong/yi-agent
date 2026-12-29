import type { PendingSideQuote } from "./textQuoteAnchor";

/**
 * Format a side-chat message that quotes a slice of conversation text.
 *
 * Every line of `quote.text` is prefixed with `> ` (Markdown blockquote). A
 * non-empty `question` is trimmed and appended after a blank line; otherwise
 * only the quoted block is returned.
 */
export function formatSideQuoteMessage(quote: PendingSideQuote, question: string): string {
  const quoted = quote.text
    .split("\n")
    .map((line) => `> ${line}`)
    .join("\n");
  const trimmedQuestion = question.trim();
  if (trimmedQuestion === "") return quoted;
  return `${quoted}\n\n${trimmedQuestion}`;
}
