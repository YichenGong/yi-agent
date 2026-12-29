import { describe, expect, it } from "vitest";
import {
  RAIL_ACTIVE_WIDTH_PX,
  RAIL_BASE_WIDTH_PX,
  RAIL_LATEST_WIDTH_PX,
  RAIL_MAX_WIDTH_PX,
  RAIL_TICK_STRIDE_PX,
  RAIL_WAVE_RADIUS_TICKS,
  computeTickWaveWeight,
  computeTickWidthPx,
  findNearestTickIndex,
} from "./railProximity";

describe("findNearestTickIndex", () => {
  it("returns null for empty tick lists or non-finite pointerY", () => {
    expect(findNearestTickIndex(10, 0)).toBeNull();
    expect(findNearestTickIndex(10, -3)).toBeNull();
    expect(findNearestTickIndex(Number.NaN, 5)).toBeNull();
    expect(findNearestTickIndex(Number.POSITIVE_INFINITY, 5)).toBeNull();
  });

  it("always returns 0 when there is only one tick", () => {
    expect(findNearestTickIndex(-20, 1)).toBe(0);
    expect(findNearestTickIndex(8, 1)).toBe(0);
    expect(findNearestTickIndex(100, 1)).toBe(0);
  });

  it("picks the closer tick when pointer sits between two lines, preferring the upper tick on exact midpoint", () => {
    // 步长 16px：第 0 根中心 8px，第 1 根中心 24px，精确中点 16px
    expect(findNearestTickIndex(15.9, 4, RAIL_TICK_STRIDE_PX)).toBe(0);
    expect(findNearestTickIndex(16, 4, RAIL_TICK_STRIDE_PX)).toBe(0);
    expect(findNearestTickIndex(16.1, 4, RAIL_TICK_STRIDE_PX)).toBe(1);
    expect(findNearestTickIndex(31.9, 4, RAIL_TICK_STRIDE_PX)).toBe(1);
    expect(findNearestTickIndex(32.1, 4, RAIL_TICK_STRIDE_PX)).toBe(2);
  });

  it("clamps pointer positions above the top padding or below the bottom padding", () => {
    expect(findNearestTickIndex(-12, 5)).toBe(0);
    expect(findNearestTickIndex(0, 5)).toBe(0);
    expect(findNearestTickIndex(500, 5)).toBe(4);
  });
});

describe("computeTickWaveWeight", () => {
  it("returns 1 at tick center, decays monotonically with distance, and drops to 0 outside radius", () => {
    const center1 = 1.5 * RAIL_TICK_STRIDE_PX; // 24px
    expect(computeTickWaveWeight(center1, 1)).toBeCloseTo(1, 5);

    const wNear = computeTickWaveWeight(center1 + 4, 1);
    const wMid = computeTickWaveWeight(center1 + 12, 1);
    const wFar = computeTickWaveWeight(center1 + 24, 1);
    expect(wNear).toBeGreaterThan(wMid);
    expect(wMid).toBeGreaterThan(wFar);
    expect(wFar).toBeGreaterThan(0);

    const boundaryDist = RAIL_WAVE_RADIUS_TICKS * RAIL_TICK_STRIDE_PX;
    expect(computeTickWaveWeight(center1 + boundaryDist, 1)).toBe(0);
    expect(computeTickWaveWeight(center1 + boundaryDist + 10, 1)).toBe(0);
    expect(computeTickWaveWeight(Number.NaN, 1)).toBe(0);
  });
});

describe("computeTickWidthPx", () => {
  it("returns base widths when waveWeight is 0 and not nearest", () => {
    expect(
      computeTickWidthPx({ isActive: false, isLatest: false, waveWeight: 0, isNearest: false }),
    ).toBe(RAIL_BASE_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: false, isLatest: true, waveWeight: 0, isNearest: false }),
    ).toBe(RAIL_LATEST_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: true, isLatest: false, waveWeight: 0, isNearest: false }),
    ).toBe(RAIL_ACTIVE_WIDTH_PX);
  });

  it("reaches max width when nearest or waveWeight is 1, and never shrinks below base width", () => {
    expect(
      computeTickWidthPx({ isActive: false, isLatest: false, waveWeight: 1, isNearest: true }),
    ).toBe(RAIL_MAX_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: false, isLatest: false, waveWeight: 0, isNearest: true }),
    ).toBe(RAIL_MAX_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: true, isLatest: false, waveWeight: 0.1, isNearest: false }),
    ).toBe(RAIL_ACTIVE_WIDTH_PX);
  });

  it("ignores neighbor wave amplification when reducedMotion is true while preserving nearest expansion", () => {
    expect(
      computeTickWidthPx({
        isActive: false,
        isLatest: false,
        waveWeight: 0.8,
        isNearest: false,
        reducedMotion: true,
      }),
    ).toBe(RAIL_BASE_WIDTH_PX);
    expect(
      computeTickWidthPx({
        isActive: false,
        isLatest: false,
        waveWeight: 0.8,
        isNearest: true,
        reducedMotion: true,
      }),
    ).toBe(RAIL_MAX_WIDTH_PX);
  });
});
