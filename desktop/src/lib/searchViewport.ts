/**
 * 会话内搜索命中节点解析与视口对位偏移计算。
 *
 * 所有滚动仍由 `TranscriptScrollCoordinator`（`requestRestore` -> `planLayout`）
 * 单一路径写入；本模块只提供纯计算，不直接触碰 `scrollTop`。
 */

/** 搜索命中对位时视口上下的默认安全留白（px）。 */
export const SEARCH_VIEWPORT_MARGIN_PX = 24;

/** 需要滚动时，默认把命中 `<mark>` 顶边摆到视口高度的 35% 处。 */
export const SEARCH_VIEWPORT_TARGET_RATIO = 0.35;

export interface MarkViewportParams {
  markTop: number;
  markBottom: number;
  rowTop: number;
  viewportTop: number;
  viewportHeight: number;
  /** 视口上下安全留白（px），默认 24。 */
  marginPx?: number;
  /** 需要滚动时，mark 顶边落到视口高度的比例（0..1），默认 0.35。 */
  targetRatio?: number;
}

/**
 * 在已挂载的消息行内查找当前命中的 `<mark>`。
 *
 * 数据层按源文本计数 `offset`，而 Markdown / KaTeX 渲染后的 DOM `<mark>`
 * 数量可能少于源文本命中数；越界时安全回退到末个/首个 `<mark>`，避免静默无高亮。
 */
export function resolveActiveSearchMark(
  row: HTMLElement,
  offset: number,
  selector = "mark.search-hit",
): HTMLElement | null {
  const marks = row.querySelectorAll<HTMLElement>(selector);
  if (marks.length === 0) return null;
  if (offset < 0) return marks[0] ?? null;
  if (offset >= marks.length) return marks[marks.length - 1] ?? null;
  return marks[offset] ?? null;
}

/**
 * 计算把目标 `<mark>` 送入视口安全区所需的 `ViewAnchor.offset`。
 *
 * - 返回 `null`：视口未布局（height <= 0）或 `<mark>` 已在安全可视区内，无需滚动。
 * - 返回 `number`：传给 `requestRestore({ itemId, offset }, { clamp: true })`。
 *   因为 `planLayout` 计算 `desired = rowTop - offset`，当长消息内 `<mark>` 远在行顶
 *   下方时返回负值是合法且期望的，最终会把 `<mark>` 顶边对到视口 `targetMarkViewportTop`。
 */
export function computeMarkRestoreOffset({
  markTop,
  markBottom,
  rowTop,
  viewportTop,
  viewportHeight,
  marginPx = SEARCH_VIEWPORT_MARGIN_PX,
  targetRatio = SEARCH_VIEWPORT_TARGET_RATIO,
}: MarkViewportParams): number | null {
  if (viewportHeight <= 0) return null;

  const margin = Math.min(marginPx, Math.floor(viewportHeight / 4));
  const relTop = markTop - viewportTop;
  const relBottom = markBottom - viewportTop;
  const markHeight = Math.max(0, markBottom - markTop);
  const safeHeight = Math.max(0, viewportHeight - 2 * margin);

  if (markHeight > safeHeight) {
    if (relTop >= margin && relTop <= viewportHeight - margin) {
      return null;
    }
  } else if (relTop >= margin && relBottom <= viewportHeight - margin) {
    return null;
  }

  const maxTargetTop = Math.max(margin, viewportHeight - markHeight - margin);
  const targetMarkViewportTop = Math.min(
    maxTargetTop,
    Math.max(margin, Math.round(viewportHeight * targetRatio)),
  );
  const markRelTop = markTop - rowTop;
  return targetMarkViewportTop - markRelTop;
}
