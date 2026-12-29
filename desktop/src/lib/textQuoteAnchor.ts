/**
 * Pure DOM-read helpers for text-selection quoting.
 *
 * No React, no DOM mutation: only read APIs (`TreeWalker`, `Range`,
 * `getClientRects`). Every function is deterministic and side-effect free so it
 * can be unit-tested under jsdom and reused by `ChatView` / `SideChatPanel`.
 */

/** A quote captured from a message, waiting to be attached to the composer. */
export interface PendingQuote {
  id: string;
  itemId: string;
  text: string;
  comment?: string;
  prefix?: string;
  suffix?: string;
  textOffset: number;
}

/** A quote forwarded into a side-chat message. */
export interface PendingSideQuote {
  itemId: string;
  text: string;
}

/** A viewport-independent rect relative to the containing element. */
export interface RelativeRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** Result of capturing a DOM selection as a quote plus its live range. */
export interface CapturedQuote {
  itemId: string;
  text: string;
  prefix?: string;
  suffix?: string;
  textOffset: number;
  range: Range;
}

/** Quote locator accepted by `resolveQuoteRange`. */
export interface QuoteLocator {
  text: string;
  prefix?: string;
  suffix?: string;
  textOffset?: number;
}

/** Maximum characters kept on each side of a captured quote for re-anchoring. */
const CONTEXT_LENGTH = 24;

interface TextSegment {
  node: Text;
  /** Inclusive start offset in the container's flat text. */
  start: number;
  /** Exclusive end offset in the container's flat text. */
  end: number;
}

interface FlatText {
  text: string;
  segments: TextSegment[];
}

const QUOTABLE_SELECTOR = '[data-quotable="true"]';
const ITEM_SELECTOR = "[data-item-id]";

/** Collect every text node under `container` into one flat string + offset map. */
function buildFlatText(container: Element): FlatText {
  const doc = container.ownerDocument;
  const segments: TextSegment[] = [];
  let text = "";
  if (!doc) return { text, segments };
  const walker = doc.createTreeWalker(container, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode();
  while (node) {
    const textNode = node as Text;
    const start = text.length;
    text += textNode.data;
    segments.push({ node: textNode, start, end: text.length });
    node = walker.nextNode();
  }
  return { text, segments };
}

/** Closest `[data-quotable="true"]` element containing `node` (or `null`). */
function quotableContainerFor(node: Node | null): HTMLElement | null {
  if (!node) return null;
  const el = node.nodeType === Node.TEXT_NODE ? node.parentElement : (node as Element);
  if (!el || typeof el.closest !== "function") return null;
  return el.closest(QUOTABLE_SELECTOR) as HTMLElement | null;
}

/**
 * Flat-text offset of the boundary point `(node, offset)` inside `container`.
 * Works for text-node points and element-node points alike by measuring the
 * text between the container start and the boundary.
 */
function flatOffsetOf(container: Element, node: Node, offset: number): number | null {
  if (!container.contains(node)) return null;
  const doc = container.ownerDocument;
  if (!doc) return null;
  const probe = doc.createRange();
  probe.setStart(container, 0);
  probe.setEnd(node, offset);
  return probe.toString().length;
}

/** Build a `Range` covering the flat-text span `[start, end)`. */
function rangeFromFlatSpan(
  doc: Document,
  segments: TextSegment[],
  start: number,
  end: number,
): Range | null {
  if (segments.length === 0 || end <= start) return null;

  let startIndex = -1;
  for (let i = 0; i < segments.length; i += 1) {
    const seg = segments[i];
    if (start < seg.end) {
      startIndex = i;
      break;
    }
  }
  // A start exactly at the end of the flat text is not a valid span here.
  if (startIndex === -1) return null;
  const startSeg = segments[startIndex];
  const startOffset = Math.max(0, start - startSeg.start);

  let endIndex = -1;
  for (let i = segments.length - 1; i >= 0; i -= 1) {
    const seg = segments[i];
    if (end > seg.start) {
      endIndex = i;
      break;
    }
  }
  if (endIndex === -1) return null;
  const endSeg = segments[endIndex];
  const endOffset = Math.min(endSeg.end - endSeg.start, end - endSeg.start);

  if (endIndex < startIndex) return null;
  if (endIndex === startIndex && endOffset < startOffset) return null;

  const range = doc.createRange();
  range.setStart(startSeg.node, startOffset);
  range.setEnd(endSeg.node, endOffset);
  return range;
}

/** Longest suffix of `context` matching the text immediately before an occurrence. */
function prefixScore(before: string, prefix: string | undefined): number {
  if (!prefix) return 0;
  const max = Math.min(before.length, prefix.length, CONTEXT_LENGTH);
  for (let k = max; k > 0; k -= 1) {
    if (before.slice(-k) === prefix.slice(-k)) return k;
  }
  return 0;
}

/** Longest prefix of `context` matching the text immediately after an occurrence. */
function suffixScore(after: string, suffix: string | undefined): number {
  if (!suffix) return 0;
  const max = Math.min(after.length, suffix.length, CONTEXT_LENGTH);
  for (let k = max; k > 0; k -= 1) {
    if (after.slice(0, k) === suffix.slice(0, k)) return k;
  }
  return 0;
}

/**
 * Capture the current DOM selection as a quote anchored to a single
 * `[data-item-id]` element.
 *
 * Rejects (returns `null`) collapsed selections, whitespace-only selections,
 * selections outside any `[data-quotable="true"]` container, selections whose
 * endpoints live in different containers, and selections spanning two items.
 */
export function captureSelectionQuote(
  selection: Selection | null,
  rootEl: HTMLElement,
): CapturedQuote | null {
  if (!selection || selection.rangeCount === 0) return null;

  // `getRangeAt(0)` is already ordered start -> end in document order, even for
  // reversed selections (anchor after focus), so it normalizes the selection.
  const range = selection.getRangeAt(0).cloneRange();
  if (range.collapsed) return null;

  const startContainer = quotableContainerFor(range.startContainer);
  const endContainer = quotableContainerFor(range.endContainer);
  if (!startContainer || !endContainer) return null;
  if (startContainer !== endContainer) return null;
  if (!rootEl.contains(startContainer)) return null;

  const itemEl = startContainer.closest(ITEM_SELECTOR) as HTMLElement | null;
  if (!itemEl || !rootEl.contains(itemEl)) return null;
  const endItemEl = endContainer.closest(ITEM_SELECTOR);
  if (endItemEl !== itemEl) return null;
  const itemId = itemEl.getAttribute("data-item-id");
  if (!itemId) return null;

  const start = flatOffsetOf(startContainer, range.startContainer, range.startOffset);
  const end = flatOffsetOf(startContainer, range.endContainer, range.endOffset);
  if (start === null || end === null || end <= start) return null;

  const { text: flat } = buildFlatText(startContainer);
  const text = flat.slice(start, end);
  if (text.trim() === "") return null;

  const prefixRaw = flat.slice(Math.max(0, start - CONTEXT_LENGTH), start);
  const suffixRaw = flat.slice(end, end + CONTEXT_LENGTH);

  const captured: CapturedQuote = {
    itemId,
    text,
    textOffset: start,
    range,
  };
  if (prefixRaw !== "") captured.prefix = prefixRaw;
  if (suffixRaw !== "") captured.suffix = suffixRaw;
  return captured;
}

/**
 * Resolve a quote back to a live `Range` inside `itemEl`.
 *
 * Prefers an exact `textOffset` slice match; otherwise enumerates every
 * occurrence of `quote.text` and picks the one with the highest combined
 * prefix/suffix context score (first occurrence wins ties).
 */
export function resolveQuoteRange(itemEl: HTMLElement, quote: QuoteLocator): Range | null {
  if (!quote.text) return null;

  let container: Element | null = null;
  if (itemEl.matches(QUOTABLE_SELECTOR)) {
    container = itemEl;
  } else {
    container = itemEl.querySelector(QUOTABLE_SELECTOR);
  }
  if (!container) return null;
  const doc = container.ownerDocument;
  if (!doc) return null;

  const { text: flat, segments } = buildFlatText(container);
  if (flat === "") return null;

  // 1. Exact textOffset hit.
  if (
    typeof quote.textOffset === "number" &&
    Number.isFinite(quote.textOffset) &&
    quote.textOffset >= 0 &&
    flat.slice(quote.textOffset, quote.textOffset + quote.text.length) === quote.text
  ) {
    const exact = rangeFromFlatSpan(
      doc,
      segments,
      quote.textOffset,
      quote.textOffset + quote.text.length,
    );
    if (exact) return exact;
  }

  // 2. Enumerate occurrences and score against prefix/suffix context.
  let bestIndex = -1;
  let bestScore = -1;
  let searchFrom = 0;
  for (;;) {
    const index = flat.indexOf(quote.text, searchFrom);
    if (index === -1) break;
    const before = flat.slice(Math.max(0, index - CONTEXT_LENGTH), index);
    const after = flat.slice(
      index + quote.text.length,
      index + quote.text.length + CONTEXT_LENGTH,
    );
    const score = prefixScore(before, quote.prefix) + suffixScore(after, quote.suffix);
    if (score > bestScore) {
      bestScore = score;
      bestIndex = index;
    }
    searchFrom = index + 1;
  }
  if (bestIndex === -1) return null;

  return rangeFromFlatSpan(doc, segments, bestIndex, bestIndex + quote.text.length);
}

/**
 * Convert `range.getClientRects()` into rects relative to `containerEl`'s
 * border box, accounting for the container's scroll offset. Empty rects
 * (zero width or height) are dropped.
 */
export function computeRelativeRects(range: Range, containerEl: HTMLElement): RelativeRect[] {
  if (typeof range.getClientRects !== "function") return [];
  const containerRect = containerEl.getBoundingClientRect();
  const originX = containerRect.left - containerEl.scrollLeft;
  const originY = containerRect.top - containerEl.scrollTop;
  const rects: RelativeRect[] = [];
  const list = range.getClientRects();
  for (let i = 0; i < list.length; i += 1) {
    const rect = list[i];
    if (!rect || rect.width <= 0 || rect.height <= 0) continue;
    rects.push({
      left: rect.left - originX,
      top: rect.top - originY,
      width: rect.width,
      height: rect.height,
    });
  }
  return rects;
}
