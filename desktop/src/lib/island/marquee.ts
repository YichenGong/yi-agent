/**
 * 走马灯的下游两个纯函数。定时器与 DOM 都在组件里（Task 6）。
 *
 * 单独抽出来的理由：越界与空列表是最容易出错的两处，而它们在 JSX 里很难断言。
 */

/**
 * `current` 是否落在 `[0, length)` 内。
 *
 * 两个导出函数共用同一条边界判据，抽出来避免两处漂移：`length <= 0`（空列表）
 * 与 `current` 越界（列表缩短后旧索引还在）必须被同一套规则处理。
 */
function indexIsUsable(current: number, length: number): boolean {
  return length > 0 && current >= 0 && current < length;
}

/** 走马灯的下一个索引。 */
export function nextMarqueeIndex(current: number, length: number): number {
  // `current` 可能因列表缩短而越界（5 条变 3 条，索引还是 4）。先归零再前进，
  // 让下一次从头部重新开始，而不是停在一个渲染时还要再取模的位置。
  if (!indexIsUsable(current, length)) return 0;
  return (current + 1) % length;
}

/**
 * 渲染时用的安全索引。
 *
 * 定时器不一定抢在重新渲染之前跑：完成项被点掉后列表变短，此时 `index` 还是
 * 旧值。直接索引会取到 `undefined` 而渲染空白一帧。
 */
export function safeMarqueeIndex(current: number, length: number): number {
  return indexIsUsable(current, length) ? current : 0;
}
