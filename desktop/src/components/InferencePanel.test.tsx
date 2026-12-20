/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import { STRIP_BASE, stripY } from "../lib/rollingDigits";
import type { ThreadTelemetrySnapshot } from "../lib/inferenceTelemetry";
import { InferencePanel } from "./InferencePanel";

afterEach(cleanup);

const emptySnapshot: ThreadTelemetrySnapshot = {
  phase: "idle",
  model: null,
  prefillTokPerSec: null,
  decodeTokPerSec: null,
  liveTokPerSec: null,
  turnAvgTokPerSec: null,
  peakTokPerSec: null,
  lastTtftMs: null,
  lastOutputTokens: null,
  lastEstimated: false,
  prefillMs: 0,
  decodeMs: 0,
  toolMs: 0,
  samples: [],
  calls: [],
  waterfall: [],
};

const activeSnapshot: ThreadTelemetrySnapshot = {
  phase: "decode",
  model: "gpt-4o-mini",
  prefillTokPerSec: 3200,
  decodeTokPerSec: 42,
  liveTokPerSec: 42,
  turnAvgTokPerSec: 38,
  peakTokPerSec: 55,
  lastTtftMs: 320,
  lastOutputTokens: 512,
  lastEstimated: false,
  prefillMs: 320,
  decodeMs: 4100,
  toolMs: 900,
  samples: [
    { ts: 0, tokPerSec: 12 },
    { ts: 500, tokPerSec: 30 },
    { ts: 1000, tokPerSec: 42, settled: true },
  ],
  calls: [],
  waterfall: [
    { id: 1, channel: "decode", text: "fn main() {" },
    { id: 2, channel: "reasoning", text: "thinking about it" },
    { id: 3, channel: "text", text: "final answer" },
  ],
};

function renderPanel(
  snapshot: ThreadTelemetrySnapshot,
  demoMode = false,
  onToggleDemoMode: () => void = () => {},
) {
  return render(
    <I18nProvider language="en">
      <InferencePanel
        snapshot={snapshot}
        demoMode={demoMode}
        onToggleDemoMode={onToggleDemoMode}
      />
    </I18nProvider>,
  );
}

describe("InferencePanel", () => {
  it("renders an empty state with a waiting hint and no -- placeholder", () => {
    renderPanel(emptySnapshot);
    const panel = screen.getByTestId("inference-panel");
    expect(panel.textContent).not.toContain("--");
    expect(panel.textContent).toContain("Waiting for inference events");
    expect(screen.getByTestId("inference-empty-hint")).toBeTruthy();
    expect(screen.queryByTestId("inference-model")).toBeNull();
    expect(screen.queryByTestId("inference-phase")).toBeNull();
  });

  it("shows Prefill and Decode speeds side by side without a switching phase badge", () => {
    renderPanel(activeSnapshot);
    const panel = screen.getByTestId("inference-panel");
    expect(panel.textContent).toContain("gpt-4o-mini");
    expect(screen.queryByTestId("inference-phase")).toBeNull();
    expect(screen.getByTestId("inference-prefill-tokps").getAttribute("aria-label")).toBe(
      "3200 tok/s",
    );
    expect(screen.getByTestId("inference-tokps").getAttribute("aria-label")).toBe("42 tok/s");
    expect(screen.getByTestId("inference-ttft").textContent).toContain("320ms");
    // Two fixed columns: Prefill on the left, Decode on the right.
    expect(panel.querySelector(".grid-cols-2")).not.toBeNull();
    expect(panel.textContent).toContain("Prefill");
    expect(panel.textContent).toContain("Decode");
    expect(panel.textContent).toContain("TTFT");
    // Three proportion segments with their ms labels.
    expect(screen.getByTestId("seg-prefill").textContent).toContain("320");
    expect(screen.getByTestId("seg-decode").textContent).toContain("4100");
    expect(screen.getByTestId("seg-tool").textContent).toContain("900");
    // Waterfall content for all three channels.
    expect(panel.textContent).toContain("fn main() {");
    expect(panel.textContent).toContain("thinking about it");
    expect(panel.textContent).toContain("final answer");
    expect(panel.querySelectorAll("[data-channel]").length).toBe(3);
    expect(panel.textContent).not.toContain("--");
  });

  it("shows pending text instead of -- when only one speed has been measured", () => {
    renderPanel({
      ...emptySnapshot,
      model: "gpt-4o-mini",
      prefillTokPerSec: 2500,
      decodeTokPerSec: null,
      lastTtftMs: null,
    });
    expect(screen.getByTestId("inference-prefill-tokps").getAttribute("aria-label")).toBe(
      "2500 tok/s",
    );
    expect(screen.getByTestId("inference-tokps").textContent).toContain("Pending");
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
    expect(screen.queryByTestId("inference-ttft")).toBeNull();
  });

  it("marks an unreported token count with ~est and never shows a fake number or --", () => {
    // The store sets `lastEstimated = (outputTokens == null)`, so this is the only
    // combination it can actually produce: an estimated count has no precise value.
    renderPanel({ ...activeSnapshot, lastOutputTokens: null, lastEstimated: true });
    const est = screen.getByTestId("inference-estimated");
    expect(est.textContent).toContain("~est");
    // No precise value means no token element at all — not a `--` placeholder.
    expect(screen.queryByTestId("inference-output-tokens")).toBeNull();
    expect(screen.getByTestId("inference-meta").textContent).not.toContain("--");
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
  });

  it("omits the whole meta row when neither a token count nor inference time exists", () => {
    renderPanel({
      ...activeSnapshot,
      lastTtftMs: null,
      lastOutputTokens: null,
      lastEstimated: false,
      decodeMs: 0,
    });
    expect(screen.queryByTestId("inference-meta")).toBeNull();
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
  });

  it("shows Prefill and Peak Decode side by side in demo mode", () => {
    renderPanel(activeSnapshot, true);
    const panel = screen.getByTestId("inference-panel");
    expect(screen.queryByTestId("inference-phase")).toBeNull();
    expect(screen.getByTestId("inference-prefill-tokps").getAttribute("aria-label")).toBe(
      "3200 tok/s",
    );
    expect(screen.getByTestId("inference-peak").getAttribute("aria-label")).toBe("55 tok/s");
    expect(screen.getByTestId("inference-ttft").textContent).toContain("320ms");
    expect(panel.textContent).not.toContain("--");
  });

  it("toggles demo via onToggleDemoMode and renders the taller demo layout at demoMode", () => {
    const onToggle = vi.fn();
    const { rerender } = renderPanel(activeSnapshot, false, onToggle);
    const button = screen.getByRole("button", { name: /demo mode/i });
    expect(button.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(button);
    expect(onToggle).toHaveBeenCalledTimes(1);

    rerender(
      <I18nProvider language="en">
        <InferencePanel
          snapshot={activeSnapshot}
          demoMode
          onToggleDemoMode={onToggle}
        />
      </I18nProvider>,
    );
    const demoButton = screen.getByRole("button", { name: /exit demo/i });
    expect(demoButton.getAttribute("aria-pressed")).toBe("true");
    // Demo shows a Peak tok/s readout and a taller chart.
    expect(screen.getByTestId("inference-peak").getAttribute("aria-label")).toContain("55");
    const chart = screen.getByTestId("inference-wave");
    expect(chart.getAttribute("height")).toBe("120");
    expect(chart.getAttribute("width")).toBeTruthy();
  });

  // ── fix round 1 ────────────────────────────────────────────────────────────

  /** The visible digits of a `RollingNumber` are its strip transforms. */
  function stripPositions(scope: HTMLElement): string[] {
    return Array.from(scope.querySelectorAll<HTMLElement>(".rolling-strip")).map(
      (el) => el.style.transform,
    );
  }

  it("scales a sub-10 rate for RollingNumber instead of showing a tenth of it", () => {
    renderPanel({ ...activeSnapshot, decodeTokPerSec: 5.3 });
    const readout = screen.getByTestId("inference-tokps");
    // 5.3 tok/s must be 53 with one fraction digit → digits 5, 3.
    // The bug passed 5 and rendered 0.5 → digits 0, 5.
    expect(stripPositions(readout)).toEqual([stripY(STRIP_BASE + 5), stripY(STRIP_BASE + 3)]);
    expect(readout.textContent).toContain(".");
    expect(readout.getAttribute("aria-label")).toBe("5.3 tok/s");
  });

  it("does not render the ~est marker when lastEstimated is false", () => {
    renderPanel(activeSnapshot);
    expect(screen.queryByTestId("inference-estimated")).toBeNull();
    expect(screen.getByTestId("inference-output-tokens").textContent).toBe("512");
  });

  it("renders the pending label rather than 0 when a side has no rate yet", () => {
    renderPanel({ ...emptySnapshot, model: "gpt-4o-mini", phase: "prefill" });
    for (const testId of ["inference-prefill-tokps", "inference-tokps"]) {
      const readout = screen.getByTestId(testId);
      expect(readout.textContent).toBe("Pending");
      expect(readout.getAttribute("aria-label")).toBe("Pending");
      expect(readout.querySelector(".rolling-number")).toBeNull();
      expect(readout.textContent).not.toContain("tok/s");
    }
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
  });

  it("never passes NaN into RollingNumber: a non-finite rate shows the pending label", () => {
    renderPanel({
      ...activeSnapshot,
      prefillTokPerSec: Number.NaN,
      decodeTokPerSec: Number.POSITIVE_INFINITY,
    });
    for (const testId of ["inference-prefill-tokps", "inference-tokps"]) {
      const readout = screen.getByTestId(testId);
      expect(readout.textContent).toBe("Pending");
      expect(readout.getAttribute("aria-label")).toBe("Pending");
      expect(readout.querySelector(".rolling-number")).toBeNull();
    }
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
  });

  it("falls back from peak to the decoded rate in demo mode before the first settlement", () => {
    renderPanel({ ...activeSnapshot, peakTokPerSec: null, decodeTokPerSec: 42 }, true);
    const peak = screen.getByTestId("inference-peak");
    expect(peak.getAttribute("aria-label")).toBe("42 tok/s");
    expect(stripPositions(peak)).toEqual([stripY(STRIP_BASE + 4), stripY(STRIP_BASE + 2)]);
  });

  it("shows the output-token and pure-inference readouts in normal mode", () => {
    renderPanel(activeSnapshot);
    const tokens = screen.getByTestId("inference-output-tokens");
    expect(tokens.textContent).toBe("512");
    expect(screen.getByTestId("inference-decode-ms").textContent).toBe("4.1s");
    expect(screen.getByTestId("inference-meta").textContent).toContain("Output tokens");
    expect(screen.getByTestId("inference-meta").textContent).toContain("Pure inference");
  });

  it("translates the wave aria label instead of leaking the i18n key", () => {
    renderPanel(activeSnapshot);
    expect(screen.getByTestId("inference-wave").getAttribute("aria-label")).toBe(
      "Throughput waveform",
    );
  });

  // ── refresh: live indicator, line numbers, wave fill, grouped rate, meta row ──

  it("renders neither a copy button nor a light/dark theme toggle", () => {
    renderPanel(activeSnapshot);
    expect(screen.queryByRole("button", { name: /copy|复制/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /light|dark/i })).toBeNull();
  });

  it("shows the live indicator and highlights the last waterfall row while a phase is active", () => {
    renderPanel(activeSnapshot);
    expect(screen.getByTestId("inference-live").textContent).toContain("Live");
    const activeRows = screen
      .getByTestId("inference-panel")
      .querySelectorAll('[data-active-line="true"]');
    expect(activeRows).toHaveLength(1);
    const rows = screen.getByTestId("inference-waterfall").querySelectorAll("[data-channel]");
    expect(activeRows[0]).toBe(rows[rows.length - 1]);
    expect(activeRows[0].className).toContain("bg-inference-active-row");
  });

  it("highlights decode lines and escapes HTML payloads in the waterfall", () => {
    const payload = "<script>alert(1)</script><img src=x onerror=alert(1)>";
    renderPanel({
      ...activeSnapshot,
      waterfall: [
        { id: 1, channel: "decode", text: "const x = 42" },
        { id: 2, channel: "decode", text: payload },
        { id: 3, channel: "reasoning", text: "const hidden = 1" },
        { id: 4, channel: "text", text: "final answer" },
      ],
    });
    const panel = screen.getByTestId("inference-panel");
    const rows = screen.getByTestId("inference-waterfall").querySelectorAll("[data-channel]");
    expect(rows).toHaveLength(4);

    const codeRow = rows[0];
    expect(codeRow.querySelector(".hljs-keyword")).not.toBeNull();
    expect(codeRow.textContent).toContain("const x = 42");

    const payloadRow = rows[1];
    expect(payloadRow.querySelector("script")).toBeNull();
    expect(payloadRow.querySelector("img")).toBeNull();
    expect(payloadRow.textContent).toContain(payload);

    const reasoningRow = rows[2];
    expect(reasoningRow.querySelector("[class*='hljs']")).toBeNull();
    expect(reasoningRow.textContent).toContain("const hidden = 1");

    const textRow = rows[3];
    expect(textRow.querySelector("[class*='hljs']")).toBeNull();
    expect(textRow.textContent).toContain("final answer");

    expect(panel.querySelector("script")).toBeNull();
    expect(panel.querySelector("img")).toBeNull();
  });

  it("hides the live indicator and highlights no row when the phase is idle", () => {
    renderPanel({ ...activeSnapshot, phase: "idle" });
    expect(screen.queryByTestId("inference-live")).toBeNull();
    expect(
      screen.getByTestId("inference-panel").querySelector('[data-active-line="true"]'),
    ).toBeNull();
  });

  it("numbers each waterfall line from 1", () => {
    renderPanel(activeSnapshot);
    const numbers = screen
      .getAllByTestId("waterfall-lineno")
      .map((el) => el.textContent?.trim());
    expect(numbers).toEqual(["1", "2", "3"]);
  });

  it("draws a gradient-filled wave area with three Y-axis ticks", () => {
    renderPanel(activeSnapshot);
    const svg = screen.getByTestId("inference-wave");
    const area = screen.getByTestId("inference-wave-area");
    expect(area.getAttribute("fill")).toMatch(/^url\(#.+\)$/);
    const gradient = svg.querySelector("linearGradient");
    expect(gradient).not.toBeNull();
    expect(gradient?.querySelector("stop")?.getAttribute("stop-color")).toBe(
      "var(--inference-wave-top)",
    );
    expect(screen.getAllByTestId("inference-wave-tick")).toHaveLength(3);
    expect(svg.outerHTML).not.toContain("NaN");
  });

  it("never emits NaN coordinates when wave samples are empty or constant", () => {
    renderPanel({ ...activeSnapshot, samples: [] });
    const emptySvg = screen.getByTestId("inference-wave");
    expect(screen.getAllByTestId("inference-wave-tick")).toHaveLength(3);
    expect(screen.getByTestId("inference-wave-area")).toBeTruthy();
    expect(emptySvg.outerHTML).not.toContain("NaN");

    cleanup();
    renderPanel({
      ...activeSnapshot,
      samples: [
        { ts: 0, tokPerSec: 30 },
        { ts: 500, tokPerSec: 30 },
      ],
    });
    const flatSvg = screen.getByTestId("inference-wave");
    expect(screen.getAllByTestId("inference-wave-tick")).toHaveLength(3);
    expect(flatSvg.outerHTML).not.toContain("NaN");

    cleanup();
    renderPanel({
      ...activeSnapshot,
      samples: [
        { ts: 0, tokPerSec: 0 },
        { ts: 500, tokPerSec: 0 },
      ],
    });
    const zeroSvg = screen.getByTestId("inference-wave");
    expect(screen.getAllByTestId("inference-wave-tick")).toHaveLength(3);
    expect(zeroSvg.outerHTML).not.toContain("NaN");
  });

  it("renders Y-axis ticks as native HTML outside the SVG without preserveAspectRatio=none", () => {
    renderPanel(activeSnapshot);
    const svg = screen.getByTestId("inference-wave");
    expect(svg.getAttribute("preserveAspectRatio")).not.toBe("none");

    const ticks = screen.getAllByTestId("inference-wave-tick");
    expect(ticks).toHaveLength(3);
    for (const tick of ticks) {
      expect(svg.contains(tick)).toBe(false);
      expect(tick.tagName.toLowerCase()).not.toBe("text");
    }
    expect(ticks.map((el) => el.textContent?.trim())).toEqual(["12", "27", "42"]);
  });

  it("matches the SVG viewBox width 1:1 to the observed container width on resize", () => {
    // InferencePanel also renders WaterfallStream, whose useStickToBottom hook owns a
    // ResizeObserver of its own. Record every observer with its observed target so this
    // test drives the one watching the SVG's host container, not whichever was built last.
    const observers: Array<{ cb: ResizeObserverCallback; target: Element | null }> = [];
    const originalRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      private readonly entry: { cb: ResizeObserverCallback; target: Element | null };
      constructor(cb: ResizeObserverCallback) {
        this.entry = { cb, target: null };
        observers.push(this.entry);
      }
      observe(target: Element) {
        this.entry.target = target;
      }
      unobserve() {}
      disconnect() {}
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    try {
      renderPanel(activeSnapshot);
      const svg = screen.getByTestId("inference-wave");
      expect(svg.getAttribute("viewBox")).toBe("0 0 240 84");

      const waveObserver = observers.find(
        (o) => o.target != null && o.target.contains(svg) && o.target !== svg,
      );
      expect(waveObserver).toBeTruthy();

      act(() => {
        waveObserver?.cb(
          [{ contentRect: { width: 488, height: 84 } } as ResizeObserverEntry],
          {} as ResizeObserver,
        );
      });

      expect(svg.getAttribute("width")).toBe("488");
      expect(svg.getAttribute("viewBox")).toBe("0 0 488 84");
      const polyline = svg.querySelector("polyline");
      expect(polyline?.getAttribute("points")).toContain("485.0,");
      expect(svg.outerHTML).not.toContain("NaN");
    } finally {
      globalThis.ResizeObserver = originalRO;
    }
  });

  it("groups thousands visually in the rate readout while keeping the aria label un-comma'd", () => {
    renderPanel(activeSnapshot);
    const prefill = screen.getByTestId("inference-prefill-tokps");
    const comma = prefill.querySelector(".rolling-comma");
    expect(comma).not.toBeNull();
    expect(comma?.textContent).toBe(",");
    expect(prefill.getAttribute("aria-label")).toBe("3200 tok/s");
    // Sub-1000 rates carry no separator.
    const decode = screen.getByTestId("inference-tokps");
    expect(decode.querySelector(".rolling-comma")).toBeNull();
    expect(decode.getAttribute("aria-label")).toBe("42 tok/s");
  });

  it("places TTFT, output tokens, and pure inference in one compact meta row", () => {
    renderPanel(activeSnapshot);
    const meta = screen.getByTestId("inference-meta");
    expect(meta.contains(screen.getByTestId("inference-ttft"))).toBe(true);
    expect(meta.contains(screen.getByTestId("inference-output-tokens"))).toBe(true);
    expect(meta.contains(screen.getByTestId("inference-decode-ms"))).toBe(true);
    expect(meta.className).toContain("justify-between");
    expect(screen.getByTestId("inference-ttft").textContent).toBe("320ms");
  });

  it("renders equal, finite proportion segments when every total is zero", () => {
    renderPanel({
      ...activeSnapshot,
      prefillMs: 0,
      decodeMs: 0,
      toolMs: 0,
    });
    const widths = Array.from(
      screen.getByTestId("inference-panel").querySelectorAll<HTMLElement>("[style]"),
    )
      .map((el) => el.getAttribute("style") ?? "")
      .filter((style) => style.includes("width"));
    expect(widths.length).toBe(3);
    expect(widths.every((style) => !style.includes("NaN"))).toBe(true);
    expect(widths.every((style) => style.includes("33.333%"))).toBe(true);
    expect(screen.getByTestId("inference-panel").innerHTML).not.toContain("NaN");
  });
});

function installScrollMetrics(
  el: HTMLElement,
  init: { scrollHeight: number; clientHeight: number; scrollTop?: number },
) {
  const state = {
    scrollHeight: init.scrollHeight,
    clientHeight: init.clientHeight,
    scrollTop: init.scrollTop ?? 0,
  };
  Object.defineProperty(el, "scrollHeight", {
    configurable: true,
    get: () => state.scrollHeight,
  });
  Object.defineProperty(el, "clientHeight", {
    configurable: true,
    get: () => state.clientHeight,
  });
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => state.scrollTop,
    set: (v: number) => {
      const max = Math.max(0, state.scrollHeight - state.clientHeight);
      state.scrollTop = Math.max(0, Math.min(v, max));
    },
  });
  return state;
}

describe("InferencePanel waterfall stick-to-bottom", () => {
  it("sticks to bottom on mid-line streaming growth and pauses when user scrolls up", () => {
    const initial: ThreadTelemetrySnapshot = {
      ...activeSnapshot,
      waterfall: [{ id: 1, channel: "text", text: "line one" }],
    };
    const { rerender } = renderPanel(initial);
    const box = screen.getByTestId("inference-waterfall");
    const metrics = installScrollMetrics(box, {
      scrollHeight: 600,
      clientHeight: 200,
      scrollTop: 400,
    });
    // Seed baseline at bottom via scroll event.
    fireEvent.scroll(box);

    // Mid-line append grows scrollHeight without changing waterfall.length.
    metrics.scrollHeight = 760;
    rerender(
      <I18nProvider language="en">
        <InferencePanel
          snapshot={{
            ...initial,
            waterfall: [{ id: 1, channel: "text", text: "line one + more wrapped text" }],
          }}
          demoMode={false}
          onToggleDemoMode={() => {}}
        />
      </I18nProvider>,
    );
    expect(metrics.scrollTop).toBe(560);

    // User scrolls up to read earlier output.
    metrics.scrollTop = 120;
    fireEvent.scroll(box);

    // New line arrives: must NOT pull user back to bottom.
    metrics.scrollHeight = 900;
    rerender(
      <I18nProvider language="en">
        <InferencePanel
          snapshot={{
            ...initial,
            waterfall: [
              { id: 1, channel: "text", text: "line one + more wrapped text" },
              { id: 2, channel: "text", text: "line two" },
            ],
          }}
          demoMode={false}
          onToggleDemoMode={() => {}}
        />
      </I18nProvider>,
    );
    expect(metrics.scrollTop).toBe(120);

    // User scrolls back to bottom -> resumes following subsequent deltas.
    metrics.scrollTop = 700;
    fireEvent.scroll(box);

    metrics.scrollHeight = 1040;
    rerender(
      <I18nProvider language="en">
        <InferencePanel
          snapshot={{
            ...initial,
            waterfall: [
              { id: 1, channel: "text", text: "line one + more wrapped text" },
              { id: 2, channel: "text", text: "line two" },
              { id: 3, channel: "text", text: "line three" },
            ],
          }}
          demoMode={false}
          onToggleDemoMode={() => {}}
        />
      </I18nProvider>,
    );
    expect(metrics.scrollTop).toBe(840);
  });

  it("binds scroll tracking properly after transitioning from empty state to active data", () => {
    const { rerender } = renderPanel(emptySnapshot);
    expect(screen.queryByTestId("inference-waterfall")).toBeNull();

    const firstData: ThreadTelemetrySnapshot = {
      ...activeSnapshot,
      waterfall: [{ id: 1, channel: "text", text: "first" }],
    };
    rerender(
      <I18nProvider language="en">
        <InferencePanel snapshot={firstData} demoMode={false} onToggleDemoMode={() => {}} />
      </I18nProvider>,
    );

    const box = screen.getByTestId("inference-waterfall");
    const metrics = installScrollMetrics(box, {
      scrollHeight: 500,
      clientHeight: 200,
      scrollTop: 300,
    });
    fireEvent.scroll(box);

    // User scrolls up.
    metrics.scrollTop = 50;
    fireEvent.scroll(box);

    // Another line arrives: should stay at 50 (not yanked to bottom).
    metrics.scrollHeight = 650;
    rerender(
      <I18nProvider language="en">
        <InferencePanel
          snapshot={{
            ...firstData,
            waterfall: [
              { id: 1, channel: "text", text: "first" },
              { id: 2, channel: "text", text: "second" },
            ],
          }}
          demoMode={false}
          onToggleDemoMode={() => {}}
        />
      </I18nProvider>,
    );
    expect(metrics.scrollTop).toBe(50);
  });
});
