import { describe, expect, it } from "vitest";
import {
  computeComposerTextareaMetrics,
  resolveComposerMaxHeight,
} from "./composerHeight";

describe("resolveComposerMaxHeight", () => {
  it("caps height from variant, mobile, and viewport rules", () => {
    const cases: Array<[string, "chat" | "home", boolean, number, number]> = [
      ["caps desktop chat at min(36vh, 320px) at 800", "chat", false, 800, 288],
      ["caps desktop chat at min(36vh, 320px) at 1200", "chat", false, 1200, 320],
      ["caps desktop home at min(50vh, 460px) at 800", "home", false, 800, 400],
      ["caps desktop home at min(50vh, 460px) at 1200", "home", false, 1200, 460],
      ["uses tighter caps on mobile for chat at 700", "chat", true, 700, 196],
      ["uses tighter caps on mobile for chat at 1000", "chat", true, 1000, 220],
      ["uses tighter caps on mobile for home at 700", "home", true, 700, 266],
      ["uses tighter caps on mobile for home at 1000", "home", true, 1000, 300],
      ["falls back to maxPx when viewportHeight is zero", "chat", false, 0, 320],
      ["falls back to maxPx when viewportHeight is NaN", "home", false, Number.NaN, 460],
      ["falls back to maxPx when viewportHeight is invalid or zero (-100)", "chat", true, -100, 220],
      ["falls back to maxPx when viewportHeight is invalid or zero (mobile home 0)", "home", true, 0, 300],
    ];
    for (const [label, variant, isMobile, viewportHeight, expected] of cases) {
      expect(resolveComposerMaxHeight(variant, isMobile, viewportHeight), label).toBe(expected);
    }
  });
});

describe("computeComposerTextareaMetrics", () => {
  it("computes height, maxHeight, and overflow from scrollHeight and viewport", () => {
    type Params = Parameters<typeof computeComposerTextareaMetrics>[0];
    const base = { minHeight: 74, variant: "chat" as const, isMobile: false, viewportHeight: 900 };
    const cases: Array<[string, Params, { heightPx: number | null; maxHeightPx: number; overflowY: string }]> = [
      [
        "returns null height and hidden overflow when scrollHeight is 0 (no-layout env)",
        { ...base, scrollHeight: 0 },
        { heightPx: null, maxHeightPx: 320, overflowY: "hidden" },
      ],
      [
        "returns null height when content fits within the 3-row baseline",
        { ...base, scrollHeight: 72 },
        { heightPx: null, maxHeightPx: 320, overflowY: "hidden" },
      ],
      [
        "grows to measured scrollHeight with hidden overflow below the cap",
        { ...base, scrollHeight: 185.2 },
        { heightPx: 186, maxHeightPx: 320, overflowY: "hidden" },
      ],
      [
        "clamps to maxHeight and enables internal scrolling when content exceeds cap (chat)",
        { ...base, scrollHeight: 520 },
        { heightPx: 320, maxHeightPx: 320, overflowY: "auto" },
      ],
      [
        "clamps to maxHeight and enables internal scrolling when content exceeds cap (home)",
        { minHeight: 78, variant: "home", isMobile: false, viewportHeight: 1000, scrollHeight: 520 },
        { heightPx: 460, maxHeightPx: 460, overflowY: "auto" },
      ],
      [
        "never lets maxHeight drop below minHeight on ultra-short viewports",
        { ...base, scrollHeight: 120, minHeight: 80, viewportHeight: 150 },
        { heightPx: 80, maxHeightPx: 80, overflowY: "auto" },
      ],
    ];
    for (const [label, params, expected] of cases) {
      expect(computeComposerTextareaMetrics(params), label).toEqual(expected);
    }
  });
});
