import { describe, it, expect } from "vitest";
import { RPC } from "./routes";
import {
  LIVE_STAGE_KEY,
  VIEWPORT_PRESETS,
  activeSteps,
  buildIframeSrc,
  computeViewportLayout,
  liveStageFromSettings,
  nextPlayableStep,
  parseLiveStage,
  validatePreviewUrl,
  writeLiveStage,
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

describe("live stage preference helpers", () => {
  it("exports the preferences.json key name", () => {
    expect(LIVE_STAGE_KEY).toBe("live_stage_enabled");
  });

  it("parses only strict boolean true as enabled", () => {
    expect(parseLiveStage(true)).toBe(true);
    expect(parseLiveStage(false)).toBe(false);
    expect(parseLiveStage("true")).toBe(false);
    expect(parseLiveStage(1)).toBe(false);
    expect(parseLiveStage(null)).toBe(false);
    expect(parseLiveStage(undefined)).toBe(false);
  });

  it("extracts live_stage_enabled from ui/settings/read payload", () => {
    expect(liveStageFromSettings({ live_stage_enabled: true })).toBe(true);
    expect(liveStageFromSettings({ live_stage_enabled: false })).toBe(false);
    expect(liveStageFromSettings({})).toBe(false);
    expect(liveStageFromSettings(null)).toBe(false);
    expect(liveStageFromSettings(undefined)).toBe(false);
  });

  it("writes live_stage_enabled via ui/settings/write", async () => {
    const calls: Array<{ method: string; params: Record<string, unknown> }> = [];
    const call = async (method: string, params: Record<string, unknown>) => {
      calls.push({ method, params });
      return { ok: true };
    };
    await writeLiveStage(call, true);
    await writeLiveStage(call, false);
    expect(calls).toEqual([
      { method: RPC.uiSettingsWrite, params: { live_stage_enabled: true } },
      { method: RPC.uiSettingsWrite, params: { live_stage_enabled: false } },
    ]);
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

  // 端口是地址的一部分：没有端口的本地地址无法确定 dev server 监听在哪，
  // 放行后只会在预览台里塞一条永远打不开的候选。`http://localhost` 被 `new URL`
  // 解析成「默认 80 端口」，故必须显式拒绝而不是靠解析失败兜底。
  it("rejects local URLs that carry no explicit port", () => {
    for (const raw of [
      "http://localhost",
      "localhost",
      "http://127.0.0.1",
      "127.0.0.1",
    ]) {
      expect(validatePreviewUrl(raw)).toEqual({
        ok: false,
        reason: "invalid_url",
      });
    }
  });

  // 主机名大小写不敏感，但路径/查询串/片段大小写有意义：只把主机名归一化为
  // 小写，其余部分逐字保留（包括「没有尾斜杠」这一既有约定）。
  it("lowercases the hostname while preserving path case and trailing-slash shape", () => {
    expect(validatePreviewUrl("http://LOCALHOST:5173/App")).toEqual({
      ok: true,
      url: "http://localhost:5173/App",
    });
    expect(validatePreviewUrl("HTTP://127.0.0.1:3000/Game?Level=2")).toEqual({
      ok: true,
      url: "http://127.0.0.1:3000/Game?Level=2",
    });
  });

  // 显式写出的 80 端口在 `new URL` 里会被当成默认端口抹掉，但它仍是用户
  // 明确给出的真实端口，不能因此被判成「没有端口」。
  it("accepts an explicitly written default port", () => {
    expect(validatePreviewUrl("http://localhost:80")).toEqual({
      ok: true,
      url: "http://localhost:80",
    });
  });
});

describe("buildIframeSrc", () => {
  it("returns the base URL unchanged when there is no reload nonce", () => {
    expect(buildIframeSrc("http://localhost:5173/", 0)).toBe(
      "http://localhost:5173/",
    );
    expect(buildIframeSrc("http://localhost:5173", -1)).toBe(
      "http://localhost:5173",
    );
  });

  it("appends the nonce while preserving other query params and the hash", () => {
    expect(buildIframeSrc("http://localhost:5173/game?level=2#top", 3)).toBe(
      "http://localhost:5173/game?level=2&_yi_reload=3#top",
    );
  });

  // 每次刷新都换 nonce：必须**替换**旧值而不是再追加一个同名参数，否则地址会
  // 随刷新次数无限变长，且服务端读到的可能是第一个值。
  it("replaces an existing nonce instead of appending a duplicate", () => {
    const once = buildIframeSrc("http://localhost:5173/game?level=2#top", 3);
    const twice = buildIframeSrc(once, 4);
    expect(twice).toBe("http://localhost:5173/game?level=2&_yi_reload=4#top");
    expect(twice.match(/_yi_reload/g)).toHaveLength(1);
  });

  it("leaves an unparsable base URL alone", () => {
    expect(buildIframeSrc("not a url", 3)).toBe("not a url");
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

describe("computeViewportLayout", () => {
  it("keeps auto viewport unscaled and fluid", () => {
    expect(computeViewportLayout(null, 360, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: null,
      frameHeight: null,
      stageWidth: null,
      stageHeight: null,
    });
  });

  it("does not upscale when the container is at least as wide as the preset", () => {
    expect(computeViewportLayout(390, 640, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 390,
      frameHeight: null,
      stageWidth: 390,
      stageHeight: null,
    });
    expect(computeViewportLayout(390, 390, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 390,
      frameHeight: null,
      stageWidth: 390,
      stageHeight: null,
    });
  });

  it("scales fixed presets down proportionally and compensates height when container is narrower", () => {
    const layout = computeViewportLayout(1024, 360, 600);
    expect(layout.scaled).toBe(true);
    expect(layout.scale).toBeCloseTo(360 / 1024, 6);
    expect(layout.frameWidth).toBe(1024);
    expect(layout.frameHeight).toBe(Math.ceil(600 / (360 / 1024)));
    expect(layout.stageWidth).toBe(360);
    expect(layout.stageHeight).toBe(600);
  });

  it("falls back safely when container dimensions are zero or non-finite", () => {
    expect(computeViewportLayout(1024, 0, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 1024,
      frameHeight: null,
      stageWidth: 1024,
      stageHeight: null,
    });
    expect(computeViewportLayout(1024, Number.NaN, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 1024,
      frameHeight: null,
      stageWidth: 1024,
      stageHeight: null,
    });
    const noHeight = computeViewportLayout(1024, 360, 0);
    expect(noHeight.scaled).toBe(true);
    expect(noHeight.frameWidth).toBe(1024);
    expect(noHeight.frameHeight).toBeNull();
    expect(noHeight.stageWidth).toBe(360);
    expect(noHeight.stageHeight).toBeNull();
  });
});
