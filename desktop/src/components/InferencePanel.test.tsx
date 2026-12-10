/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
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
  it("renders an empty state with -- and a waiting hint without crashing", () => {
    renderPanel(emptySnapshot);
    const panel = screen.getByTestId("inference-panel");
    expect(panel.textContent).toContain("--");
    expect(panel.textContent).toContain("Waiting for inference events");
    expect(screen.getByTestId("inference-empty-hint")).toBeTruthy();
  });

  it("shows model, phase badge, tok/s reading, TTFT, three ms segments, and all waterfall channels", () => {
    renderPanel(activeSnapshot);
    const panel = screen.getByTestId("inference-panel");
    expect(panel.textContent).toContain("gpt-4o-mini");
    expect(screen.getByTestId("inference-phase").textContent).toContain("Decoding");
    // RollingNumber is purely visual (aria-hidden strip); the container carries the
    // real value in aria-label.
    expect(screen.getByTestId("inference-tokps").getAttribute("aria-label")).toContain("42");
    expect(panel.textContent).toContain("TTFT");
    expect(panel.textContent).toContain("320");
    // Three proportion segments with their ms labels.
    expect(screen.getByTestId("seg-prefill").textContent).toContain("320");
    expect(screen.getByTestId("seg-decode").textContent).toContain("4100");
    expect(screen.getByTestId("seg-tool").textContent).toContain("900");
    // Waterfall content for all three channels.
    expect(panel.textContent).toContain("fn main() {");
    expect(panel.textContent).toContain("thinking about it");
    expect(panel.textContent).toContain("final answer");
    expect(panel.querySelectorAll("[data-channel]").length).toBe(3);
  });

  it("marks an unreported token count with ~est and shows -- instead of a fake number", () => {
    // The store sets `lastEstimated = (outputTokens == null)`, so this is the only
    // combination it can actually produce: an estimated count has no precise value.
    renderPanel({ ...activeSnapshot, lastOutputTokens: null, lastEstimated: true });
    const est = screen.getByTestId("inference-estimated");
    expect(est.textContent).toContain("~est");
    expect(screen.getByTestId("inference-output-tokens").textContent).toBe("--");
  });

  it("toggles demo via onToggleDemoMode and renders the peaked demo layout at demoMode", () => {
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
    // Demo shows a Peak tok/s primary readout and a taller chart.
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
    renderPanel({ ...activeSnapshot, liveTokPerSec: 5.3 });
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

  it("renders -- rather than 0 when the primary rate is null in normal mode", () => {
    renderPanel({ ...emptySnapshot, model: "gpt-4o-mini", phase: "prefill" });
    const readout = screen.getByTestId("inference-tokps");
    expect(readout.textContent).toContain("--");
    expect(readout.getAttribute("aria-label")).toContain("--");
    expect(readout.querySelector(".rolling-number")).toBeNull();
  });

  it("renders -- when the primary rate is non-finite instead of passing NaN into RollingNumber", () => {
    renderPanel({ ...activeSnapshot, liveTokPerSec: Number.NaN });
    const readout = screen.getByTestId("inference-tokps");
    expect(readout.textContent).toContain("--");
    expect(readout.getAttribute("aria-label")).toBe("-- tok/s");
    expect(readout.querySelector(".rolling-number")).toBeNull();
  });

  it("keeps the live rate as the demo readout before the first peak settlement", () => {
    renderPanel(
      { ...activeSnapshot, peakTokPerSec: null, liveTokPerSec: 42 },
      true,
    );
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
