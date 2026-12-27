/**
 * Browser-only fixture for the inference telemetry panel.
 *
 * Renders the **real** `InferencePanel` at the everyday sidebar width (340px).
 * Nothing here fakes the layout — the panel reads only its `snapshot` prop, so
 * this view is exactly what `ThreadDetailPanel` shows.
 *
 * `window.inferenceProbe` drives theme / estimated / layout so the screenshot
 * CLI can reach every combination without a fixture reload.
 */
import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";

import { InferencePanel } from "../../src/components/InferencePanel";
import type { ThreadTelemetrySnapshot } from "../../src/lib/inferenceTelemetry";
import { applyTheme, type Theme } from "../../src/lib/theme";
import "../../src/index.css";

type Layout = "gallery" | "single";

/** A mid-turn snapshot: streaming decode, one settled call, a real waterfall. */
function activeSnapshot(): ThreadTelemetrySnapshot {
  const samples = Array.from({ length: 40 }, (_, i) => {
    // A realistic ramp: prefill valley, decode plateau, one settled peak.
    const ramp = Math.min(i / 6, 1);
    const jitter = ((i * 7) % 5) - 2;
    return { ts: 1000 + i * 40, tokPerSec: Math.round((60 + ramp * 120 + jitter) * 10) / 10 };
  });
  samples.push({ ts: 2600, tokPerSec: 176.4, settled: true });

  const waterfall = [
    { id: 1, channel: "reasoning" as const, text: "The caller passes a path, so I should check" },
    { id: 2, channel: "reasoning" as const, text: "whether it already exists before writing." },
    { id: 3, channel: "text" as const, text: "I'll add the guard in session.rs:" },
    { id: 4, channel: "decode" as const, text: '{"path": "src/lib/session.ts", ' },
    { id: 5, channel: "decode" as const, text: '"new_string": "  if (!fs.existsSync(p)) {"' },
    { id: 6, channel: "text" as const, text: "then re-run the focused test." },
    { id: 7, channel: "decode" as const, text: '"old_string": "  const p = resolve(id);"}' },
    { id: 8, channel: "reasoning" as const, text: "Guard first, then assert the old behaviour." },
  ].map((line, i) => ({ ...line, id: i + 1 }));

  return {
    phase: "decode",
    model: "claude-sonnet-4-5",
    // 900 prompt tokens in 412ms of prefill, and the live decode rate — the two
    // readings the panel now shows side by side.
    prefillTokPerSec: 2184.5,
    decodeTokPerSec: 184.6,
    liveTokPerSec: 184.6,
    turnAvgTokPerSec: 171.2,
    peakTokPerSec: 176.4,
    lastTtftMs: 412,
    lastOutputTokens: 1284,
    lastEstimated: false,
    prefillMs: 412,
    decodeMs: 6840,
    toolMs: 1250,
    samples,
    calls: [
      {
        callSeq: 1,
        model: "claude-sonnet-4-5",
        inputTokens: 900,
        ttftMs: 412,
        decodeMs: 6840,
        totalMs: 7252,
        tokPerSec: 176.4,
        estimated: false,
        aborted: false,
      },
    ],
    waterfall,
  };
}

/** The degraded state: a provider that never reported a token count. */
function estimatedSnapshot(): ThreadTelemetrySnapshot {
  return {
    ...activeSnapshot(),
    phase: "idle",
    // A provider that reported neither a prompt size nor a token count: both
    // speed columns fall back to the pending label rather than a dash.
    prefillTokPerSec: null,
    decodeTokPerSec: null,
    liveTokPerSec: null,
    lastOutputTokens: null,
    lastEstimated: true,
    samples: [],
    waterfall: [],
  };
}

function Panel({ layout, estimated }: { layout: Layout; estimated: boolean }) {
  const snapshot = estimated ? estimatedSnapshot() : activeSnapshot();
  return (
    <div
      className="h-full overflow-hidden border-x border-line bg-surface"
      style={{ width: 340 }}
      data-inference-fixture="default"
    >
      <InferencePanel snapshot={snapshot} />
    </div>
  );
}

function Gallery({ estimated }: { estimated: boolean }) {
  return (
    <div className="flex h-full items-stretch gap-4 p-4">
      <Panel layout="gallery" estimated={estimated} />
    </div>
  );
}

declare global {
  interface Window {
    inferenceProbe?: {
      theme: (theme: Theme) => void;
      estimated: (on: boolean) => void;
      layout: (layout: Layout) => void;
    };
  }
}

function App() {
  const [layout, setLayout] = useState<Layout>("single");
  const [estimated, setEstimated] = useState(false);
  const layoutRef = useRef(layout);
  const estimatedRef = useRef(estimated);
  layoutRef.current = layout;
  estimatedRef.current = estimated;

  useEffect(() => {
    window.inferenceProbe = {
      theme: (theme) => applyTheme(theme),
      estimated: (on) => flushSync(() => setEstimated(on)),
      layout: (next) => flushSync(() => setLayout(next)),
    };
    applyTheme("dark");
  }, []);

  return layout === "gallery" ? (
    <Gallery estimated={estimated} />
  ) : (
    <div className="h-full p-4">
      <Panel layout="single" estimated={estimated} />
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<App />);
