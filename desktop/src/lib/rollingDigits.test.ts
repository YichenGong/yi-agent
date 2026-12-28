import { describe, expect, it } from "vitest";
import type { Direction } from "./rollingDigits";
import {
  BASE_MS,
  MAX_MS,
  MAX_STAGGER_MS,
  PER_STEP_MS,
  STAGGER_MS,
  digitDelayMs,
  digitDurationMs,
  digitMove,
  splitDigits,
  stripY,
} from "./rollingDigits";

describe("splitDigits", () => {
  it("splits a number into digits, most significant first, ignoring sign and fraction", () => {
    const cases: Array<[number, number[]]> = [
      [1234, [1, 2, 3, 4]],
      [0, [0]],
      [-42, [4, 2]],
      [12.9, [1, 2]],
    ];
    for (const [input, expected] of cases) {
      expect(splitDigits(input)).toEqual(expected);
    }
  });
});

describe("digitMove", () => {
  it("computes the roll steps and direction for each digit transition", () => {
    const cases: Array<[[number, number, Direction], { steps: number; direction: number }]> = [
      [[9, 0, 1], { steps: 1, direction: 1 }],
      [[0, 9, 1], { steps: 9, direction: 1 }],
      [[0, 9, -1], { steps: 1, direction: -1 }],
      [[9, 0, -1], { steps: 9, direction: -1 }],
      [[4, 4, 1], { steps: 0, direction: 0 }],
      [[4, 7, 0], { steps: 0, direction: 0 }],
    ];
    for (const [[from, to, delta], expected] of cases) {
      expect(digitMove(from, to, delta)).toEqual(expected);
    }
  });
});

describe("digitDurationMs", () => {
  it("is zero for no movement, grows with steps, and caps at MAX_MS", () => {
    expect(digitDurationMs(0)).toBe(0);
    expect(digitDurationMs(1)).toBe(BASE_MS);
    expect(digitDurationMs(3)).toBe(BASE_MS + 2 * PER_STEP_MS);
    expect(digitDurationMs(3)).toBe(410);
    expect(digitDurationMs(99)).toBe(MAX_MS);
  });
});

describe("digitDelayMs", () => {
  it("starts the least significant digit immediately", () => {
    expect(digitDelayMs(0)).toBe(0);
    expect(digitDelayMs(1)).toBe(STAGGER_MS);
  });

  it("caps the stagger", () => {
    expect(digitDelayMs(20)).toBe(MAX_STAGGER_MS);
  });
});

describe("stripY", () => {
  it("translates by one line box per position", () => {
    // 位置单位必须跟着窗口走：窗口是 `1lh`，位移就只能是 `lh`。用 `em` 会按
    // 12px 而非继承行高（16px）换算，滚到底时窗口里露出相邻行的半截。
    expect(stripY(10)).toBe("translateY(-10lh)");
  });
});