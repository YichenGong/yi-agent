import { describe, it, expect } from "vitest";
import {
  LIVE_PREVIEW_FLAG,
  VIEWPORT_PRESETS,
  activeSteps,
  nextPlayableStep,
  validatePreviewUrl,
  type PreviewStep,
} from "./preview";

/** 造一个只关心门控字段的时间轴节点，其余字段给稳定的缺省值。 */
function step(n: number, skipped = false): PreviewStep {
  return {
    step: n,
    turn_id: null,
    timestamp_ms: n * 1000,
    files: [`src/f${n}.ts`],
    summary: `更新 src/f${n}.ts`,
    skipped,
  };
}

describe("LIVE_PREVIEW_FLAG", () => {
  it("is the exact key registered in yi-agent-flags", () => {
    expect(LIVE_PREVIEW_FLAG).toBe("live_preview");
  });
});

describe("validatePreviewUrl", () => {
  it("accepts localhost and 127.0.0.1 over http", () => {
    expect(validatePreviewUrl("http://localhost:5173")).toEqual({
      ok: true,
      url: "http://localhost:5173",
    });
    expect(validatePreviewUrl("http://127.0.0.1:3000/game")).toEqual({
      ok: true,
      url: "http://127.0.0.1:3000/game",
    });
  });

  it("auto-prepends http:// for a bare host:port", () => {
    expect(validatePreviewUrl("localhost:5173")).toEqual({
      ok: true,
      url: "http://localhost:5173",
    });
    expect(validatePreviewUrl("127.0.0.1:3000/game")).toEqual({
      ok: true,
      url: "http://127.0.0.1:3000/game",
    });
  });

  it("trims surrounding whitespace before validating", () => {
    expect(validatePreviewUrl("  http://localhost:5173  ")).toEqual({
      ok: true,
      url: "http://localhost:5173",
    });
  });

  it("rejects the empty string", () => {
    expect(validatePreviewUrl("")).toEqual({ ok: false, reason: "empty" });
    expect(validatePreviewUrl("   ")).toEqual({ ok: false, reason: "empty" });
  });

  it("rejects non-http protocols that could execute or expose local files", () => {
    for (const raw of [
      "https://example.com",
      "file:///etc/passwd",
      "javascript:alert(1)",
      "data:text/html,<h1>x</h1>",
    ]) {
      const result = validatePreviewUrl(raw);
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.reason).toBe("disallowed_origin");
    }
  });

  it("rejects http on a non-local host (public or LAN)", () => {
    for (const raw of [
      "http://192.168.1.2:5173",
      "http://example.com:8080",
      "http://10.0.0.5:3000",
    ]) {
      const result = validatePreviewUrl(raw);
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.reason).toBe("disallowed_origin");
    }
  });

  it("rejects hosts that only look local (suffix, trailing dot, userinfo prefix)", () => {
    for (const raw of [
      "https://localhost:5173",
      "http://localhost.evil.com:5173",
      "http://127.0.0.1@evil.com",
      "http://localhost.:5173",
    ]) {
      const result = validatePreviewUrl(raw);
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.reason).toBe("disallowed_origin");
    }
  });

  it("rejects embedded userinfo even when the real host is local", () => {
    for (const raw of [
      "http://evil.com@localhost:5173",
      "http://user:pass@127.0.0.1:3000",
    ]) {
      const result = validatePreviewUrl(raw);
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.reason).toBe("disallowed_origin");
    }
  });

  it("reports malformed input distinctly from a disallowed origin", () => {
    expect(validatePreviewUrl("http://")).toEqual({
      ok: false,
      reason: "invalid_url",
    });
  });
});

describe("activeSteps", () => {
  it("drops skipped steps and keeps chronological order", () => {
    const steps = [step(1), step(2, true), step(3), step(4)];
    expect(activeSteps(steps).map((s) => s.step)).toEqual([1, 3, 4]);
  });

  it("sorts by step number even if the input is unordered", () => {
    const steps = [step(3), step(1), step(2)];
    expect(activeSteps(steps).map((s) => s.step)).toEqual([1, 2, 3]);
  });

  it("returns an empty array when everything is skipped", () => {
    expect(activeSteps([step(1, true), step(2, true)])).toEqual([]);
  });
});

describe("nextPlayableStep", () => {
  it("returns the first playable step when nothing is selected yet", () => {
    expect(nextPlayableStep([step(1), step(2)], null)).toBe(1);
  });

  it("skips steps marked skipped", () => {
    const steps = [step(1), step(2, true), step(3, true), step(4)];
    expect(nextPlayableStep(steps, 1)).toBe(4);
  });

  it("starts from the first playable when the current head is skipped", () => {
    const steps = [step(1, true), step(2), step(3)];
    expect(nextPlayableStep(steps, 1)).toBe(2);
  });

  it("returns null at the end of the timeline", () => {
    expect(nextPlayableStep([step(1), step(2), step(3)], 3)).toBeNull();
  });

  it("returns null when every remaining step is skipped", () => {
    expect(nextPlayableStep([step(1), step(2, true), step(3, true)], 1)).toBeNull();
  });

  it("returns null for an empty timeline", () => {
    expect(nextPlayableStep([], null)).toBeNull();
  });
});

describe("VIEWPORT_PRESETS", () => {
  it("exposes auto and the three fixed widths the plan names", () => {
    const byId = Object.fromEntries(VIEWPORT_PRESETS.map((p) => [p.id, p.width]));
    expect(byId.auto).toBeNull();
    expect(byId.desktop).toBe(1024);
    expect(byId.tablet).toBe(768);
    expect(byId.mobile).toBe(390);
  });

  it("has a unique id per preset", () => {
    const ids = VIEWPORT_PRESETS.map((p) => p.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});
