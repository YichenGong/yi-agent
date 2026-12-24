export type ComposerVariant = "chat" | "home";

interface ComposerHeightSpec {
  viewportRatio: number;
  maxPx: number;
}

const DESKTOP_SPECS: Record<ComposerVariant, ComposerHeightSpec> = {
  chat: { viewportRatio: 0.36, maxPx: 320 },
  home: { viewportRatio: 0.5, maxPx: 460 },
};

const MOBILE_SPECS: Record<ComposerVariant, ComposerHeightSpec> = {
  chat: { viewportRatio: 0.28, maxPx: 220 },
  home: { viewportRatio: 0.38, maxPx: 300 },
};

export interface ComposerTextareaMetrics {
  /** Pixel height for `textarea.style.height`; `null` resets to native `rows` height. */
  heightPx: number | null;
  /** Effective max height in pixels for the current tier & viewport. */
  maxHeightPx: number;
  /** Internal vertical overflow mode. */
  overflowY: "auto" | "hidden";
}

export function resolveComposerMaxHeight(
  variant: ComposerVariant,
  isMobile: boolean,
  viewportHeight: number,
): number {
  const spec = (isMobile ? MOBILE_SPECS : DESKTOP_SPECS)[variant];
  if (!Number.isFinite(viewportHeight) || viewportHeight <= 0) {
    return spec.maxPx;
  }
  return Math.min(Math.floor(viewportHeight * spec.viewportRatio), spec.maxPx);
}

export function computeComposerTextareaMetrics(params: {
  scrollHeight: number;
  minHeight: number;
  variant: ComposerVariant;
  isMobile: boolean;
  viewportHeight: number;
}): ComposerTextareaMetrics {
  const { scrollHeight, minHeight, variant, isMobile, viewportHeight } = params;
  const effectiveMin = Math.max(0, Number.isFinite(minHeight) ? Math.ceil(minHeight) : 0);
  const rawMax = resolveComposerMaxHeight(variant, isMobile, viewportHeight);
  const effectiveMax = Math.max(effectiveMin, rawMax);

  if (!Number.isFinite(scrollHeight) || scrollHeight <= 0) {
    return { heightPx: null, maxHeightPx: effectiveMax, overflowY: "hidden" };
  }

  const measured = Math.ceil(scrollHeight);
  if (measured <= effectiveMin) {
    return { heightPx: null, maxHeightPx: effectiveMax, overflowY: "hidden" };
  }
  if (measured <= effectiveMax) {
    return { heightPx: measured, maxHeightPx: effectiveMax, overflowY: "hidden" };
  }
  return { heightPx: effectiveMax, maxHeightPx: effectiveMax, overflowY: "auto" };
}

/**
 * Compute the baseline pixel height for `rows` lines using computed typography & box metrics.
 * Returns 0 when computed styles are unavailable (e.g. headless jsdom without layout).
 */
export function measureTextareaMinHeight(el: HTMLTextAreaElement, rows = 3): number {
  if (typeof window === "undefined" || typeof window.getComputedStyle !== "function") {
    return 0;
  }
  const style = window.getComputedStyle(el);
  const fontSize = Number.parseFloat(style.fontSize);
  const parsedLineHeight = Number.parseFloat(style.lineHeight);
  const lineHeight = Number.isFinite(parsedLineHeight)
    ? parsedLineHeight
    : Number.isFinite(fontSize)
      ? fontSize * 1.4
      : 0;
  if (lineHeight <= 0) return 0;

  const num = (v: string) => {
    const parsed = Number.parseFloat(v);
    return Number.isFinite(parsed) ? parsed : 0;
  };
  const verticalChrome =
    num(style.paddingTop) +
    num(style.paddingBottom) +
    num(style.borderTopWidth) +
    num(style.borderBottomWidth);

  return Math.ceil(lineHeight * rows + verticalChrome);
}
