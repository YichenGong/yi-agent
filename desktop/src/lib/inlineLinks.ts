/**
 * Inline-link range engine for the desktop composer.
 *
 * A `DraftInlineLink` spans the token INCLUDING its leading `@`: in the text
 * `"请看 @接口文档 吧"` the link whose label is `"接口文档"` has `start` at the
 * `@` and `end = start + 1 + label.length` — both offsets are UTF-16 code units
 * (the unit `<textarea>.selectionStart` / `selectionEnd` use). The wire type
 * `InlineLink` instead uses UTF-8 byte offsets; convert at the send/render
 * boundary with `draftLinksToWire` / `wireLinksToUtf16`.
 *
 * Everything here is pure (no DOM, no React) so it can be unit tested and reused
 * by the composer, the thread store's text reconciliation, and message bubbles.
 */

import type { InlineLink } from "./generated/InlineLink";

/** A link while editing: offsets are UTF-16 code units into the draft text. */
export interface DraftInlineLink {
  /** Stable per-draft identity for React keys, hit-testing, and editing. */
  id: string;
  /** Start of the token's leading `@` (UTF-16 offset). */
  start: number;
  /** End of the token, exclusive (UTF-16 offset). */
  end: number;
  /** The selected label, without the leading `@`. */
  label: string;
  /** The validated absolute URL (http/https only). */
  url: string;
}

/** One undo/redo checkpoint: text, links, and the selection at that moment. */
export interface DraftSnapshot {
  text: string;
  links: DraftInlineLink[];
  selectionStart: number;
  selectionEnd: number;
}

/** Result of an edit that produces a new draft state. */
export interface InlineLinkEdit {
  text: string;
  links: DraftInlineLink[];
  caret: number;
}

/**
 * Validate and normalize a user-supplied URL.
 *
 * Only `http://` and `https://` with a non-empty host are accepted; credentials
 * or whitespace/control characters are rejected. When `allowImplicitHttps` is
 * true, a scheme-less input such as `example.com/doc` is prefixed with
 * `https://` (any other scheme, e.g. `javascript:` or `file:`, is still
 * rejected rather than treated as a host).
 */
export function normalizeHttpUrl(raw: string, allowImplicitHttps = false): string | null {
  const trimmed = raw.trim();
  if (!trimmed || /[\s\u0000-\u001f\u007f]/.test(trimmed)) return null;
  if (/^https?:\/\//i.test(trimmed)) {
    return isPlausibleHttpUrl(trimmed) ? trimmed : null;
  }
  if (!allowImplicitHttps) return null;
  // Any other explicit scheme (`javascript:`, `data:`, `file:`, `ftp:`, ...)
  // must not be mistaken for a host: `scheme:` with a scheme-like prefix is
  // rejected. A port (`localhost:3000`) is allowed because the part before the
  // colon there is a host, not followed by `//`.
  const schemeMatch = /^([a-z][a-z0-9+.-]*):/i.exec(trimmed);
  if (schemeMatch) {
    const rest = trimmed.slice(schemeMatch[0].length);
    // `localhost:3000` / `example.com:8080/path`: after the colon comes port
    // digits (optionally followed by `/`), not a scheme payload (which starts a
    // non-numeric path or `//`).
    const looksLikePort = /^\d+(?:[/?#]|$)/.test(rest);
    if (!looksLikePort) return null;
  }
  const prefixed = `https://${trimmed}`;
  return isPlausibleHttpUrl(prefixed) ? prefixed : null;
}

function isPlausibleHttpUrl(url: string): boolean {
  const m = /^https?:\/\/([^/?#]+)(?:[/?#].*)?$/i.exec(url);
  if (!m) return false;
  let authority = m[1];
  // Strip optional userinfo (`user:pass@host`) — we accept it, but the host is
  // what must be non-empty.
  const at = authority.lastIndexOf("@");
  if (at >= 0) authority = authority.slice(at + 1);
  // Strip optional port.
  const colon = authority.lastIndexOf(":");
  let host = authority;
  if (colon >= 0) {
    const maybePort = authority.slice(colon + 1);
    if (/^\d+$/.test(maybePort)) host = authority.slice(0, colon);
    else return false; // trailing colon without a port is not a valid host
  }
  return host.length > 0 && !/[<>"'`]/.test(host);
}

/**
 * Convert a UTF-16 code-unit offset into a UTF-8 byte offset.
 *
 * Offsets inside a surrogate pair clamp to the start of that code point.
 */
export function utf16ToUtf8Offset(text: string, utf16Offset: number): number {
  const target = Math.max(0, Math.min(text.length, utf16Offset));
  let utf16 = 0;
  let utf8 = 0;
  for (const ch of text) {
    if (utf16 >= target) break;
    const cp = ch.codePointAt(0)!;
    const utf16Len = cp > 0xffff ? 2 : 1;
    const utf8Len =
      cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    if (utf16 + utf16Len > target) {
      // Offset fell inside this code point (a surrogate pair): clamp to its start.
      break;
    }
    utf16 += utf16Len;
    utf8 += utf8Len;
  }
  return utf8;
}

/**
 * Convert a UTF-8 byte offset into a UTF-16 code-unit offset.
 *
 * Offsets inside a multi-byte character clamp to the start of that character;
 * offsets past the end clamp to `text.length`.
 */
export function utf8ToUtf16Offset(text: string, utf8Offset: number): number {
  const target = Math.max(0, utf8Offset);
  let utf16 = 0;
  let utf8 = 0;
  for (const ch of text) {
    if (utf8 >= target) break;
    const cp = ch.codePointAt(0)!;
    const utf16Len = cp > 0xffff ? 2 : 1;
    const utf8Len =
      cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    if (utf8 + utf8Len > target) break;
    utf16 += utf16Len;
    utf8 += utf8Len;
  }
  return utf16;
}

/** Draft links (UTF-16) -> wire links (UTF-8), dropping invalid ranges. */
export function draftLinksToWire(
  text: string,
  links: DraftInlineLink[],
): InlineLink[] {
  const out: InlineLink[] = [];
  for (const link of links) {
    if (link.start < 0 || link.end > text.length || link.start >= link.end) continue;
    out.push({
      start: utf16ToUtf8Offset(text, link.start),
      end: utf16ToUtf8Offset(text, link.end),
      url: link.url,
    });
  }
  return out;
}

/**
 * Wire links (UTF-8) -> ordered UTF-16 ranges for rendering.
 *
 * Invalid, out-of-range, non-boundary, disallowed-scheme, and overlapping
 * entries are dropped (overlap keeps the earlier one). Ranges are sorted by
 * `start`.
 */
export function wireLinksToUtf16(
  text: string,
  links: InlineLink[] | undefined,
): Array<{ start: number; end: number; url: string }> {
  if (!links || links.length === 0) return [];
  const byteLen = utf16ToUtf8Offset(text, text.length);
  const mapped: Array<{ start: number; end: number; url: string }> = [];
  for (const link of links) {
    if (
      !link ||
      typeof link.start !== "number" ||
      typeof link.end !== "number" ||
      typeof link.url !== "string"
    ) {
      continue;
    }
    // The wire is a rendering boundary: never let a disallowed scheme
    // (`javascript:`, `data:`, `file:`, ...) from persisted or remote history
    // reach an `<a href>`.
    const url = normalizeHttpUrl(link.url);
    if (url === null) continue;
    if (link.start < 0 || link.end > byteLen || link.start >= link.end) continue;
    const start = utf8ToUtf16Offset(text, link.start);
    const end = utf8ToUtf16Offset(text, link.end);
    if (
      utf16ToUtf8Offset(text, start) !== link.start ||
      utf16ToUtf8Offset(text, end) !== link.end ||
      start >= end
    ) {
      // Offset landed inside a multi-byte character.
      continue;
    }
    mapped.push({ start, end, url });
  }
  mapped.sort((a, b) => a.start - b.start || a.end - b.end);
  const out: Array<{ start: number; end: number; url: string }> = [];
  let prevEnd = -1;
  for (const link of mapped) {
    if (link.start < prevEnd) continue;
    prevEnd = link.end;
    out.push(link);
  }
  return out;
}

let nextLinkId = 0;
function freshLinkId(existing: DraftInlineLink[]): string {
  const used = new Set(existing.map((l) => l.id));
  let id: string;
  do {
    nextLinkId += 1;
    id = `link-${nextLinkId}`;
  } while (used.has(id));
  return id;
}

/**
 * Turn the selected range into an atomic `@label` token bound to `rawUrl`.
 *
 * Surrounding whitespace is trimmed so it stays outside the token; a selection
 * that already begins with `@` does not get a second one. Returns `null` when
 * the URL is invalid, the trimmed selection is empty, or it spans a newline.
 */
export function applyLinkToSelection(
  text: string,
  links: DraftInlineLink[],
  selStart: number,
  selEnd: number,
  rawUrl: string,
): InlineLinkEdit | null {
  const url = normalizeHttpUrl(rawUrl);
  if (!url) return null;
  const from = Math.max(0, Math.min(text.length, Math.min(selStart, selEnd)));
  const to = Math.max(0, Math.min(text.length, Math.max(selStart, selEnd)));
  if (from >= to) return null;
  let trimmed = text.slice(from, to);
  if (trimmed.includes("\n") || trimmed.includes("\r")) return null;
  const leadWs = trimmed.length - trimmed.trimStart().length;
  const trailWs = trimmed.length - trimmed.trimEnd().length;
  trimmed = trimmed.trim();
  if (!trimmed) return null;
  const startAbs = from + leadWs;
  const endAbs = to - trailWs;
  // A selection that already overlaps an existing token is rejected: the
  // caller should unlink/edit first.
  for (const l of links) {
    if (l.start < endAbs && l.end > startAbs) return null;
  }
  const hasAt = trimmed.startsWith("@");
  const label = hasAt ? trimmed.slice(1) : trimmed;
  if (!label) return null;
  const inserted = hasAt ? trimmed : `@${trimmed}`;
  const nextText = text.slice(0, startAbs) + inserted + text.slice(endAbs);
  const delta = inserted.length - (endAbs - startAbs);
  const tokenStart = startAbs;
  const tokenEnd = startAbs + inserted.length;
  const nextLinks: DraftInlineLink[] = links
    .filter((l) => l.end <= startAbs || l.start >= endAbs)
    .map((l) =>
      l.start >= endAbs ? { ...l, start: l.start + delta, end: l.end + delta } : { ...l },
    );
  nextLinks.push({
    id: freshLinkId(nextLinks),
    start: tokenStart,
    end: tokenEnd,
    label,
    url,
  });
  nextLinks.sort((a, b) => a.start - b.start);
  return { text: nextText, links: nextLinks, caret: tokenEnd };
}

/** Replace the URL of the link with `id`; `null` if id is unknown or URL invalid. */
export function updateLinkUrl(
  links: DraftInlineLink[],
  id: string,
  rawUrl: string,
): DraftInlineLink[] | null {
  const url = normalizeHttpUrl(rawUrl, true);
  if (!url) return null;
  if (!links.some((l) => l.id === id)) return null;
  return links.map((l) => (l.id === id ? { ...l, url } : l));
}

/** Remove the binding and the leading `@`, shifting later tokens left by one. */
export function unlinkToken(
  text: string,
  links: DraftInlineLink[],
  id: string,
): InlineLinkEdit | null {
  const idx = links.findIndex((l) => l.id === id);
  if (idx < 0) return null;
  const target = links[idx];
  if (target.start < 0 || target.end > text.length || target.start >= target.end) return null;
  const slice = text.slice(target.start, target.end);
  const hasAt = slice.startsWith("@");
  const removedAt = hasAt ? target.start : -1;
  const nextText = hasAt
    ? text.slice(0, target.start) + text.slice(target.start + 1)
    : text;
  const shift = hasAt ? 1 : 0;
  const nextLinks = links
    .filter((l) => l.id !== id)
    .map((l) => (l.start > target.start ? { ...l, start: l.start - shift, end: l.end - shift } : { ...l }));
  return { text: nextText, links: nextLinks, caret: removedAt >= 0 ? removedAt : target.start };
}

/**
 * Expand a non-collapsed selection so it covers any token it partially
 * overlaps. A collapsed caret is returned unchanged (cursor stepping is done
 * by `stepCursorLeft` / `stepCursorRight`).
 */
export function normalizeSelectionForLinks(
  selStart: number,
  selEnd: number,
  links: DraftInlineLink[],
): { start: number; end: number } {
  let start = Math.min(selStart, selEnd);
  let end = Math.max(selStart, selEnd);
  if (start === end) return { start, end };
  let changed = true;
  while (changed) {
    changed = false;
    for (const l of links) {
      if (l.start < end && l.end > start) {
        if (l.start < start) {
          start = l.start;
          changed = true;
        }
        if (l.end > end) {
          end = l.end;
          changed = true;
        }
      }
    }
  }
  return { start, end };
}

/** ArrowLeft: inside (or at the end of) a token jump to its start; else one left. */
export function stepCursorLeft(caret: number, links: DraftInlineLink[]): number {
  for (const l of links) {
    if (l.start < caret && caret <= l.end) return l.start;
  }
  return Math.max(0, caret - 1);
}

/** ArrowRight: inside (or at the start of) a token jump to its end; else one right. */
export function stepCursorRight(caret: number, links: DraftInlineLink[]): number {
  for (const l of links) {
    if (l.start <= caret && caret < l.end) return l.end;
  }
  return caret + 1;
}

function removeTokenAt(
  text: string,
  links: DraftInlineLink[],
  target: DraftInlineLink,
): InlineLinkEdit {
  const nextText = text.slice(0, target.start) + text.slice(target.end);
  const delta = target.end - target.start;
  const nextLinks = links
    .filter((l) => l.id !== target.id)
    .map((l) => (l.start >= target.end ? { ...l, start: l.start - delta, end: l.end - delta } : l));
  return { text: nextText, links: nextLinks, caret: target.start };
}

/**
 * Backspace: when the collapsed caret sits exactly at a token's end, delete the
 * whole token. Any other position returns `null` (let native deletion run and
 * reconcile afterwards).
 */
export function deleteBackwardAtomic(
  text: string,
  links: DraftInlineLink[],
  selStart: number,
  selEnd: number,
): InlineLinkEdit | null {
  if (selStart !== selEnd) return null;
  const target = links.find((l) => l.end === selStart);
  if (!target) return null;
  return removeTokenAt(text, links, target);
}

/**
 * Delete: when the collapsed caret sits exactly at a token's start, delete the
 * whole token. Any other position returns `null`.
 */
export function deleteForwardAtomic(
  text: string,
  links: DraftInlineLink[],
  selStart: number,
  selEnd: number,
): InlineLinkEdit | null {
  if (selStart !== selEnd) return null;
  const target = links.find((l) => l.start === selStart);
  if (!target) return null;
  return removeTokenAt(text, links, target);
}

/**
 * Shift/drop inline links after an arbitrary text change (typing, pasting,
 * deleting, dropped paths, ...).
 *
 * Uses the longest common prefix/suffix to locate the replaced region. Links
 * entirely before the change stay; links entirely after shift by the length
 * delta; links overlapping the change survive only if the resulting slice
 * still equals `"@" + label`. Every surviving link is re-validated against the
 * new text.
 */
export function reconcileLinksAfterTextChange(
  prevText: string,
  nextText: string,
  prevLinks: DraftInlineLink[],
): DraftInlineLink[] {
  if (prevLinks.length === 0) return [];
  if (prevText === nextText) return verifyLinks(nextText, prevLinks);
  const prevLen = prevText.length;
  const nextLen = nextText.length;
  let prefix = 0;
  const maxPrefix = Math.min(prevLen, nextLen);
  while (prefix < maxPrefix && prevText[prefix] === nextText[prefix]) prefix++;
  let suffix = 0;
  const maxSuffix = Math.min(prevLen - prefix, nextLen - prefix);
  while (
    suffix < maxSuffix &&
    prevText[prevLen - 1 - suffix] === nextText[nextLen - 1 - suffix]
  ) {
    suffix++;
  }
  const delta = nextLen - prevLen;
  const changeStart = prefix;
  const changeEnd = prevLen - suffix;
  const nextLinks: DraftInlineLink[] = [];
  for (const link of prevLinks) {
    if (link.end <= changeStart) {
      nextLinks.push(link);
    } else if (link.start >= changeEnd) {
      nextLinks.push({ ...link, start: link.start + delta, end: link.end + delta });
    } else {
      // Overlaps the changed region: map each endpoint by whether it sits
      // before or after the change, then let `verifyLinks` drop the link if
      // its interior no longer equals `"@" + label`.
      const mappedStart =
        link.start < changeStart ? link.start : Math.max(changeStart, link.start + delta);
      const mappedEnd =
        link.end > changeEnd ? link.end + delta : Math.min(nextLen, link.end + delta);
      if (mappedStart >= 0 && mappedEnd <= nextLen && mappedStart < mappedEnd) {
        nextLinks.push({ ...link, start: mappedStart, end: mappedEnd });
      }
    }
  }
  const verified = verifyLinks(nextText, nextLinks);
  verified.sort((a, b) => a.start - b.start);
  const out: DraftInlineLink[] = [];
  let prevEnd = -1;
  for (const link of verified) {
    if (link.start < prevEnd) continue;
    prevEnd = link.end;
    out.push(link);
  }
  return out;
}

function verifyLinks(text: string, links: DraftInlineLink[]): DraftInlineLink[] {
  const out: DraftInlineLink[] = [];
  for (const l of links) {
    if (l.start < 0 || l.end > text.length || l.start >= l.end) continue;
    if (text.slice(l.start, l.end) !== "@" + l.label) continue;
    out.push(l);
  }
  return out;
}

/**
 * Bounded undo/redo history for the composer's text + links + selection.
 *
 * `push(snapshot)` records a state BEFORE the edit; `undo(current)` returns the
 * previous state (and records `current` for redo); `redo(current)` returns the
 * next state (and records `current` for undo). At most 64 entries are kept per
 * stack; beyond that the oldest is evicted. Pushing a new state clears the redo
 * stack.
 */
export class DraftUndoStack {
  static readonly LIMIT = 64;
  private undoStack: DraftSnapshot[] = [];
  private redoStack: DraftSnapshot[] = [];

  push(snapshot: DraftSnapshot): void {
    this.undoStack.push(cloneSnapshot(snapshot));
    if (this.undoStack.length > DraftUndoStack.LIMIT) {
      this.undoStack.splice(0, this.undoStack.length - DraftUndoStack.LIMIT);
    }
    this.redoStack = [];
  }

  undo(current: DraftSnapshot): DraftSnapshot | null {
    const prev = this.undoStack.pop();
    if (!prev) return null;
    this.redoStack.push(cloneSnapshot(current));
    if (this.redoStack.length > DraftUndoStack.LIMIT) {
      this.redoStack.splice(0, this.redoStack.length - DraftUndoStack.LIMIT);
    }
    return prev;
  }

  redo(current: DraftSnapshot): DraftSnapshot | null {
    const next = this.redoStack.pop();
    if (!next) return null;
    this.undoStack.push(cloneSnapshot(current));
    if (this.undoStack.length > DraftUndoStack.LIMIT) {
      this.undoStack.splice(0, this.undoStack.length - DraftUndoStack.LIMIT);
    }
    return next;
  }

  reset(): void {
    this.undoStack = [];
    this.redoStack = [];
  }

  get canUndo(): boolean {
    return this.undoStack.length > 0;
  }

  get canRedo(): boolean {
    return this.redoStack.length > 0;
  }
}

function cloneSnapshot(s: DraftSnapshot): DraftSnapshot {
  return {
    text: s.text,
    links: s.links.map((l) => ({ ...l })),
    selectionStart: s.selectionStart,
    selectionEnd: s.selectionEnd,
  };
}
