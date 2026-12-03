import { describe, expect, it } from "vitest";
import { detectPeekTrigger, nextIslandPhase } from "./stateMachine";
import type { IslandModel } from "./model";

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

describe("detectPeekTrigger", () => {
  it("returns false when only running items are added or changed", () => {
    const next: IslandModel = {
      ...EMPTY,
      running: [{ slot: "local", threadId: "r1", title: "Task 1" }],
    };
    expect(detectPeekTrigger(EMPTY, next)).toBe(false);
  });

  it("returns true when a new awaiting item appears", () => {
    const next: IslandModel = {
      ...EMPTY,
      awaiting: [{ slot: "local", threadId: "a1", title: "Approve", awaitingSince: 1000 }],
    };
    expect(detectPeekTrigger(EMPTY, next)).toBe(true);
  });

  it("returns false when the same awaiting item remains unchanged", () => {
    const model: IslandModel = {
      ...EMPTY,
      awaiting: [{ slot: "local", threadId: "a1", title: "Approve", awaitingSince: 1000 }],
    };
    expect(detectPeekTrigger(model, model)).toBe(false);
  });

  it("returns true when a new finished item appears", () => {
    const prev: IslandModel = {
      ...EMPTY,
      finished: [{ slot: "local", threadId: "f1", title: "One", outcome: "completed", completedAt: 1000 }],
    };
    const next: IslandModel = {
      ...EMPTY,
      finished: [
        { slot: "local", threadId: "f2", title: "Two", outcome: "failed", completedAt: 2000 },
        { slot: "local", threadId: "f1", title: "One", outcome: "completed", completedAt: 1000 },
      ],
    };
    expect(detectPeekTrigger(prev, next)).toBe(true);
  });

  it("returns false when an item is removed (read/cleared)", () => {
    const prev: IslandModel = {
      ...EMPTY,
      finished: [{ slot: "local", threadId: "f1", title: "One", outcome: "completed", completedAt: 1000 }],
    };
    expect(detectPeekTrigger(prev, EMPTY)).toBe(false);
  });

  it("treats the same threadId in a different slot as a new item", () => {
    const prevFinished: IslandModel = {
      ...EMPTY,
      finished: [
        { slot: "local", threadId: "t1", title: "Local", outcome: "completed", completedAt: 1000 },
      ],
    };
    const nextFinished: IslandModel = {
      ...EMPTY,
      finished: [
        { slot: "gpu-1", threadId: "t1", title: "Remote", outcome: "completed", completedAt: 2000 },
        { slot: "local", threadId: "t1", title: "Local", outcome: "completed", completedAt: 1000 },
      ],
    };
    expect(detectPeekTrigger(prevFinished, nextFinished)).toBe(true);

    const prevAwaiting: IslandModel = {
      ...EMPTY,
      awaiting: [{ slot: "local", threadId: "t1", title: "Local", awaitingSince: 1000 }],
    };
    const nextAwaiting: IslandModel = {
      ...EMPTY,
      awaiting: [
        { slot: "local", threadId: "t1", title: "Local", awaitingSince: 1000 },
        { slot: "gpu-1", threadId: "t1", title: "Remote", awaitingSince: 2000 },
      ],
    };
    expect(detectPeekTrigger(prevAwaiting, nextAwaiting)).toBe(true);
  });
});

describe("nextIslandPhase", () => {
  it("always returns hidden when model is empty", () => {
    expect(nextIslandPhase("expanded", true, true, false)).toBe("hidden");
    expect(nextIslandPhase("collapsing", true, false, false)).toBe("hidden");
  });

  it("moves compact -> expanding when wantExpanded is true with motion", () => {
    expect(nextIslandPhase("compact", false, true, false)).toBe("expanding");
  });

  it("jumps directly to expanded when reducedMotion is true", () => {
    expect(nextIslandPhase("compact", false, true, true)).toBe("expanded");
  });

  it("moves expanded -> collapsing when wantExpanded becomes false with motion", () => {
    expect(nextIslandPhase("expanded", false, false, false)).toBe("collapsing");
  });

  it("jumps directly to compact when reducedMotion is true", () => {
    expect(nextIslandPhase("expanded", false, false, true)).toBe("compact");
  });

  it("reverses collapsing back to expanding if user re-hovers mid-collapse", () => {
    expect(nextIslandPhase("collapsing", false, true, false)).toBe("expanding");
  });
});
