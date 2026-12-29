export const RAIL_TICK_STRIDE_PX = 16;
export const RAIL_WAVE_RADIUS_TICKS = 2.2;
export const RAIL_BASE_WIDTH_PX = 10;
export const RAIL_LATEST_WIDTH_PX = 14;
export const RAIL_ACTIVE_WIDTH_PX = 16;
export const RAIL_MAX_WIDTH_PX = 22;

export interface TickWidthOptions {
  isActive: boolean;
  isLatest: boolean;
  waveWeight: number;
  isNearest: boolean;
  reducedMotion?: boolean;
}

/**
 * 根据鼠标相对刻度列表顶部的纵向坐标 `pointerY`，找出距离中心最近的一根刻度下标。
 * - 每根刻度槽高 `stridePx`，第 `i` 根中心位于 `(i + 0.5) * stridePx`。
 * - 精确落在两根线中点（与上下中心等距）时，严格 `<` 比较保证稳定归属偏上的刻度。
 * - 落在首/尾刻度外侧（如轨道上下内边距）时自动归属首/尾刻度。
 */
export function findNearestTickIndex(
  pointerY: number,
  tickCount: number,
  stridePx = RAIL_TICK_STRIDE_PX,
): number | null {
  if (tickCount <= 0 || !Number.isFinite(pointerY) || stridePx <= 0) {
    return null;
  }
  let bestIndex = 0;
  let bestDist = Math.abs(pointerY - 0.5 * stridePx);
  for (let i = 1; i < tickCount; i += 1) {
    const center = (i + 0.5) * stridePx;
    const dist = Math.abs(pointerY - center);
    if (dist < bestDist) {
      bestDist = dist;
      bestIndex = i;
    }
  }
  return bestIndex;
}

/**
 * 计算单根刻度的平滑余弦衰减权重（范围 [0, 1]）。
 * 中心处为 1，距离达到或超过 `radiusTicks` 格步长时平滑归 0。
 */
export function computeTickWaveWeight(
  pointerY: number,
  tickIndex: number,
  stridePx = RAIL_TICK_STRIDE_PX,
  radiusTicks = RAIL_WAVE_RADIUS_TICKS,
): number {
  if (!Number.isFinite(pointerY) || stridePx <= 0 || radiusTicks <= 0) {
    return 0;
  }
  const center = (tickIndex + 0.5) * stridePx;
  const distTicks = Math.abs(pointerY - center) / stridePx;
  if (distTicks >= radiusTicks) {
    return 0;
  }
  return 0.5 * (1 + Math.cos((Math.PI * distTicks) / radiusTicks));
}

/**
 * 将波浪权重与当前状态映射为刻度线渲染宽度（px）。
 */
export function computeTickWidthPx({
  isActive,
  isLatest,
  waveWeight,
  isNearest,
  reducedMotion = false,
}: TickWidthOptions): number {
  const baseWidth = isActive
    ? RAIL_ACTIVE_WIDTH_PX
    : isLatest
      ? RAIL_LATEST_WIDTH_PX
      : RAIL_BASE_WIDTH_PX;

  if (isNearest) {
    return RAIL_MAX_WIDTH_PX;
  }
  if (reducedMotion || waveWeight <= 0) {
    return baseWidth;
  }
  const clamped = Math.min(1, Math.max(0, waveWeight));
  const waveWidth = RAIL_BASE_WIDTH_PX + clamped * (RAIL_MAX_WIDTH_PX - RAIL_BASE_WIDTH_PX);
  return Math.round(Math.max(baseWidth, waveWidth) * 2) / 2;
}
