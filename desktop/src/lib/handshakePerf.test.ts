import { describe, expect, it } from "vitest";
import { createHandshakePerf, type HandshakePerfSummary } from "./handshakePerf";

describe("handshakePerf", () => {
  it("computes phase timings and identifies the slowest meta call", () => {
    let t = 1000;
    const reported: HandshakePerfSummary[] = [];
    const tracker = createHandshakePerf({
      remote: true,
      hintsCount: 5,
      now: () => t,
      report: (s) => reported.push(s),
    });

    t = 1120;
    tracker.markInit();
    tracker.markMeta("build/info", 40);
    tracker.markMeta("flags/list", 55);
    t = 1300;
    tracker.markMeta("thread/listAll", 180);
    tracker.markList();
    t = 1360;
    tracker.markSelect("cache_none");
    const summary = tracker.finish(true);

    expect(reported).toEqual([summary]);
    expect(summary).toEqual({
      remote: true,
      hintsCount: 5,
      initMs: 120,
      listMs: 180,
      metaMs: 180,
      slowestMeta: { name: "thread/listAll", ms: 180 },
      selectMs: 60,
      selectPath: "cache_none",
      totalMs: 360,
      ok: true,
    });
  });

  it("handles early failure before list or select completes", () => {
    let t = 500;
    const reported: HandshakePerfSummary[] = [];
    const tracker = createHandshakePerf({
      remote: true,
      hintsCount: 0,
      now: () => t,
      report: (s) => reported.push(s),
    });

    t = 950;
    const summary = tracker.finish(false);
    expect(reported).toEqual([summary]);
    expect(summary).toEqual({
      remote: true,
      hintsCount: 0,
      initMs: 450,
      listMs: 0,
      metaMs: 0,
      slowestMeta: null,
      selectMs: null,
      selectPath: "unknown",
      totalMs: 450,
      ok: false,
    });
  });
});
