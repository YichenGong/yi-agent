import { describe, expect, it } from "vitest";
import {
  computeComposerTextareaMetrics,
  resolveComposerMaxHeight,
} from "./composerHeight";

describe("resolveComposerMaxHeight", () => {
  it("caps desktop chat at min(36vh, 320px)", () => {
    expect(resolveComposerMaxHeight("chat", false, 800)).toBe(288);
    expect(resolveComposerMaxHeight("chat", false, 1200)).toBe(320);
  });

  it("caps desktop home at min(50vh, 460px)", () => {
    expect(resolveComposerMaxHeight("home", false, 800)).toBe(400);
    expect(resolveComposerMaxHeight("home", false, 1200)).toBe(460);
  });

  it("uses tighter caps on mobile for both chat and home", () => {
    expect(resolveComposerMaxHeight("chat", true, 700)).toBe(196);
    expect(resolveComposerMaxHeight("chat", true, 1000)).toBe(220);
    expect(resolveComposerMaxHeight("home", true, 700)).toBe(266);
    expect(resolveComposerMaxHeight("home", true, 1000)).toBe(300);
  });

  it("falls back to maxPx when viewportHeight is invalid or zero", () => {
    expect(resolveComposerMaxHeight("chat", false, 0)).toBe(320);
    expect(resolveComposerMaxHeight("home", false, Number.NaN)).toBe(460);
    expect(resolveComposerMaxHeight("chat", true, -100)).toBe(220);
    expect(resolveComposerMaxHeight("home", true, 0)).toBe(300);
  });
});

describe("computeComposerTextareaMetrics", () => {
  it("returns null height and hidden overflow when scrollHeight is 0 (no-layout env)", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 0,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: null,
      maxHeightPx: 320,
      overflowY: "hidden",
    });
  });

  it("returns null height when content fits within the 3-row baseline", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 72,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: null,
      maxHeightPx: 320,
      overflowY: "hidden",
    });
  });

  it("grows to measured scrollHeight with hidden overflow below the cap", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 185.2,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: 186,
      maxHeightPx: 320,
      overflowY: "hidden",
    });
  });

  it("clamps to maxHeight and enables internal scrolling when content exceeds cap", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 520,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: 320,
      maxHeightPx: 320,
      overflowY: "auto",
    });

    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 520,
        minHeight: 78,
        variant: "home",
        isMobile: false,
        viewportHeight: 1000,
      }),
    ).toEqual({
      heightPx: 460,
      maxHeightPx: 460,
      overflowY: "auto",
    });
  });

  it("never lets maxHeight drop below minHeight on ultra-short viewports", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 120,
        minHeight: 80,
        variant: "chat",
        isMobile: false,
        viewportHeight: 150,
      }),
    ).toEqual({
      heightPx: 80,
      maxHeightPx: 80,
      overflowY: "auto",
    });
  });
});
