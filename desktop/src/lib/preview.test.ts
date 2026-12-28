import { describe, it, expect } from "vitest";
import { RPC } from "./routes";
import {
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
  it("parses only strict boolean true as enabled (parseLiveStage and liveStageFromSettings)", () => {
    const rows: Array<[string, unknown, boolean]> = [
      ["boolean true", true, true],
      ["boolean false", false, false],
      ["string 'true'", "true", false],
      ["number 1", 1, false],
      ["null", null, false],
      ["undefined", undefined, false],
    ];
    for (const [label, input, expected] of rows) {
      expect(parseLiveStage(input), `parse: ${label}`).toBe(expected);
      expect(
        liveStageFromSettings({ live_stage_enabled: input }),
        `from settings: ${label}`,
      ).toBe(expected);
    }
    expect(liveStageFromSettings({}), "missing key").toBe(false);
    expect(liveStageFromSettings(null), "null settings").toBe(false);
    expect(liveStageFromSettings(undefined), "undefined settings").toBe(false);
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
  it("normalizes and accepts local URLs", () => {
    const cases: Array<[string, string, string]> = [
      ["accepts localhost over http", "http://localhost:5173", "http://localhost:5173"],
      ["accepts 127.0.0.1 over http", "http://127.0.0.1:3000/game", "http://127.0.0.1:3000/game"],
      ["auto-prepends http:// for a bare host:port (localhost)", "localhost:5173", "http://localhost:5173"],
      ["auto-prepends http:// for a bare host:port (127.0.0.1)", "127.0.0.1:3000/game", "http://127.0.0.1:3000/game"],
      ["trims surrounding whitespace before validating", "  http://localhost:5173  ", "http://localhost:5173"],
      // 主机名大小写不敏感，但路径/查询串/片段大小写有意义：只把主机名归一化为
      // 小写，其余部分逐字保留（包括「没有尾斜杠」这一既有约定）。
      ["lowercases the hostname while preserving path case", "http://LOCALHOST:5173/App", "http://localhost:5173/App"],
      ["lowercases the hostname while preserving query case", "HTTP://127.0.0.1:3000/Game?Level=2", "http://127.0.0.1:3000/Game?Level=2"],
      // 显式写出的 80 端口在 `new URL` 里会被当成默认端口抹掉，但它仍是用户
      // 明确给出的真实端口，不能因此被判成「没有端口」。
      ["accepts an explicitly written default port", "http://localhost:80", "http://localhost:80"],
    ];
    for (const [label, raw, expected] of cases) {
      expect(validatePreviewUrl(raw), label).toEqual({ ok: true, url: expected });
    }
  });

  it("rejects empty and malformed local URLs", () => {
    const cases: Array<[string, string, "empty" | "invalid_url"]> = [
      ["empty string", "", "empty"],
      ["whitespace-only string", "   ", "empty"],
      ["malformed input", "http://", "invalid_url"],
      ["local URL without explicit port (localhost)", "http://localhost", "invalid_url"],
      ["local URL without explicit port (localhost bare)", "localhost", "invalid_url"],
      ["local URL without explicit port (127.0.0.1)", "http://127.0.0.1", "invalid_url"],
      ["local URL without explicit port (127.0.0.1 bare)", "127.0.0.1", "invalid_url"],
    ];
    // 端口是地址的一部分：没有端口的本地地址无法确定 dev server 监听在哪，
    // 放行后只会在预览台里塞一条永远打不开的候选。`http://localhost` 被 `new URL`
    // 解析成「默认 80 端口」，故必须显式拒绝而不是靠解析失败兜底。
    for (const [label, raw, reason] of cases) {
      expect(validatePreviewUrl(raw), label).toEqual({ ok: false, reason });
    }
  });

  it("rejects non-local or userinfo URLs as disallowed origins", () => {
    const cases: Array<[string, string[]]> = [
      [
        "non-http protocols that could execute or expose local files",
        ["https://example.com", "file:///etc/passwd", "javascript:alert(1)", "data:text/html,<h1>x</h1>"],
      ],
      [
        "http on a non-local host (public or LAN)",
        ["http://192.168.1.2:5173", "http://example.com:8080", "http://10.0.0.5:3000"],
      ],
      [
        "hosts that only look local (suffix, trailing dot, userinfo prefix)",
        [
          "https://localhost:5173",
          "http://localhost.evil.com:5173",
          "http://127.0.0.1@evil.com",
          "http://localhost.:5173",
        ],
      ],
      [
        "embedded userinfo even when the real host is local",
        ["http://evil.com@localhost:5173", "http://user:pass@127.0.0.1:3000"],
      ],
    ];
    for (const [group, raws] of cases) {
      for (const raw of raws) {
        const result = validatePreviewUrl(raw);
        expect(result.ok, `${group}: ${raw}`).toBe(false);
        if (!result.ok) expect(result.reason, `${group}: ${raw}`).toBe("disallowed_origin");
      }
    }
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
  it("filters and orders playable steps", () => {
    const cases: Array<[string, PreviewStep[], number[]]> = [
      ["drops skipped steps and keeps chronological order", [step(1), step(2, true), step(3), step(4)], [1, 3, 4]],
      ["sorts by step number even if the input is unordered", [step(3), step(1), step(2)], [1, 2, 3]],
    ];
    for (const [label, steps, expected] of cases) {
      expect(activeSteps(steps).map((s) => s.step), label).toEqual(expected);
    }
    expect(activeSteps([step(1, true), step(2, true)]), "returns an empty array when everything is skipped").toEqual([]);
  });
});

describe("nextPlayableStep", () => {
  it("picks the next playable step across timeline states", () => {
    const cases: Array<[string, PreviewStep[], number | null, number | null]> = [
      ["returns the first playable step when nothing is selected yet", [step(1), step(2)], null, 1],
      ["skips steps marked skipped", [step(1), step(2, true), step(3, true), step(4)], 1, 4],
      ["starts from the first playable when the current head is skipped", [step(1, true), step(2), step(3)], 1, 2],
      ["returns null at the end of the timeline", [step(1), step(2), step(3)], 3, null],
      ["returns null when every remaining step is skipped", [step(1), step(2, true), step(3, true)], 1, null],
      ["returns null for an empty timeline", [], null, null],
    ];
    for (const [label, steps, current, expected] of cases) {
      expect(nextPlayableStep(steps, current), label).toBe(expected);
    }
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
