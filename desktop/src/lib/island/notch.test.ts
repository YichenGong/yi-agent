import { describe, expect, it } from "vitest";
import {
  buildCompactWings,
  computeCompactSize,
  computeExpandedHeaderHeight,
  DEFAULT_SCREEN_NOTCH,
  type ScreenNotchInfo,
} from "./notch";
import type { IslandModel } from "./model";

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const MBP14: ScreenNotchInfo = {
  hasNotch: true,
  notchWidth: 180,
  notchHeight: 38,
  screenWidth: 1512,
};

describe("computeCompactSize", () => {
  it("wraps physical notch width symmetrically with 84px wings and 10px ears", () => {
    expect(computeCompactSize(MBP14)).toEqual({
      bodyWidth: 180 + 84 * 2,
      totalWidth: 180 + 84 * 2 + 20,
      height: 38,
      notchSpacerWidth: 180,
    });
  });

  it("uses compact pill size without spacer on non-notch screens", () => {
    expect(computeCompactSize(DEFAULT_SCREEN_NOTCH)).toEqual({
      bodyWidth: 200,
      totalWidth: 220,
      height: 32,
      notchSpacerWidth: 0,
    });
  });

  it("clamps notch height to at least 32px", () => {
    expect(
      computeCompactSize({ hasNotch: true, notchWidth: 180, notchHeight: 24, screenWidth: 1440 })
        .height,
    ).toBe(32);
  });
});

describe("computeExpandedHeaderHeight", () => {
  it("reserves physical notch height on notch displays", () => {
    expect(computeExpandedHeaderHeight(MBP14)).toBe(38);
  });

  it("uses compact 10px top inset on non-notch displays", () => {
    expect(computeExpandedHeaderHeight(DEFAULT_SCREEN_NOTCH)).toBe(10);
  });
});

describe("buildCompactWings", () => {
  it("returns null for empty model", () => {
    expect(buildCompactWings(EMPTY)).toBeNull();
  });

  it("builds compact wings for every state combination", () => {
    const cases: Array<[string, IslandModel, ReturnType<typeof buildCompactWings>]> = [
      [
        "shows spinner on left and running count on right when only running",
        {
          ...EMPTY,
          running: [
            { slot: "local", threadId: "r1", title: "A" },
            { slot: "local", threadId: "r2", title: "B" },
          ],
        },
        {
          left: { kind: "spinner", tone: "neutral" },
          right: { kind: "icon", label: "2 运行", tone: "neutral" },
          ariaLabel: "2 个运行中",
        },
      ],
      [
        "shows warning awaiting badge on right when running and awaiting coexist",
        {
          awaiting: [{ slot: "local", threadId: "a1", title: "Approve", awaitingSince: 1000 }],
          running: [{ slot: "local", threadId: "r1", title: "Run" }],
          finished: [],
          finishedOverflow: 0,
        },
        {
          left: { kind: "spinner", label: "1", tone: "neutral" },
          right: { kind: "icon", icon: "⏸", label: "1", tone: "warning" },
          ariaLabel: "1 个运行中，1 个待审批",
        },
      ],
      [
        "shows danger badge when finished contains a failure",
        {
          awaiting: [],
          running: [],
          finished: [{ slot: "local", threadId: "f1", title: "Fail", outcome: "failed", completedAt: 1000 }],
          finishedOverflow: 2,
        },
        {
          left: { kind: "icon", icon: "✗", tone: "danger" },
          right: { kind: "icon", label: "3 完成", tone: "danger" },
          ariaLabel: "3 个已完成（含失败）",
        },
      ],
      [
        "shows success badge when finished has no failures",
        {
          awaiting: [],
          running: [],
          finished: [{ slot: "local", threadId: "f1", title: "Done", outcome: "completed", completedAt: 1000 }],
          finishedOverflow: 0,
        },
        {
          left: { kind: "icon", icon: "✓", tone: "success" },
          right: { kind: "icon", label: "1 完成", tone: "success" },
          ariaLabel: "1 个已完成",
        },
      ],
    ];
    for (const [label, model, expected] of cases) {
      expect(buildCompactWings(model), label).toEqual(expected);
    }
  });
});
