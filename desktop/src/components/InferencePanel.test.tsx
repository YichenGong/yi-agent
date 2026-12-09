/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import type { ThreadTelemetrySnapshot } from "../lib/inferenceTelemetry";
import { InferencePanel } from "./InferencePanel";

afterEach(cleanup);

const emptySnapshot: ThreadTelemetrySnapshot = {
  phase: "idle",
  model: null,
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
    // eslint-disable-next-line no-console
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

  it("marks lastEstimated with a ~est label", () => {
    renderPanel({ ...activeSnapshot, lastEstimated: true });
    const est = screen.getByTestId("inference-estimated");
    expect(est.textContent).toContain("~est");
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
});
