/**
 * Browser-only fixture for the `/compact` four-state progress card.
 *
 * Renders the **real** `CompactCard` and the project's own `index.css`, so the
 * screenshot proves the shipped card styling rather than a lookalike. Nothing here
 * reproduces the card's markup: every row, badge and bar on screen comes from
 * `src/components/CompactCard.tsx`.
 *
 * The four phases a card can hold sit one per row, each under a caption:
 *
 * 1. running       — `startedAt` four seconds in the past, so the elapsed counter
 *                    shows a real non-zero value instead of `0s`;
 * 2. compacted     — a realistic stats payload (36 → 4 messages, 48,200 → 12,400
 *                    tokens): the `-74%` badge, the ratio bar and both rows only
 *                    appear when the numbers are real, so they must be here;
 * 3. not_reduced   — the neutral "history too short" state, which is not an error;
 * 4. failed        — a long error (CJK + one unbroken ASCII path) plus a live
 *                    重试 button, which only renders when `onRetry` is passed.
 *
 * `window.compactCardProbe` mirrors `processProbe`: `set({ theme })` drives the
 * palette through the same `applyTheme` the app uses, `set({ layout, phase })` can
 * narrow the gallery to a single card, and `state()` reports what is showing.
 */
import { useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { CompactCard } from "../../src/components/CompactCard";
import type { CompactNoticeBody, CompactStats } from "../../src/lib/session";
import { applyTheme, type Theme } from "../../src/lib/theme";
import "../../src/index.css";

type Phase = "running" | "compacted" | "not_reduced" | "failed";
type Layout = "gallery" | "single";

/** Captions in the same chrome style `process-panel.tsx` uses for its `TITLES`. */
const TITLES: Record<Phase, string> = {
  running: "① 进行中 · 计时 4s",
  compacted: "② 完成 · 48,200 → 12,400 token（-74%）",
  not_reduced: "③ 无需压缩 · 历史较短",
  failed: "④ 失败 · 长错误 + 重试",
};

const GALLERY: Phase[] = ["running", "compacted", "not_reduced", "failed"];

/** Shared start instant, four seconds before the page loads. */
const STARTED_AT = Date.now() - 4200;

function compactedBody(stats?: CompactStats): CompactNoticeBody {
  return {
    kind: "compact",
    phase: "compacted",
    startedAt: STARTED_AT,
    finishedAt: STARTED_AT + 3640,
    ...(stats === undefined ? {} : { stats }),
  };
}

/**
 * The stats payload the brief asks for: 36 → 4 messages and 48,200 → 12,400 tokens
 * render the `-74%` badge, the ratio bar at 26% and the `36 条 → 4 条` row.
 */
const STATS: CompactStats = {
  beforeMessages: 36,
  afterMessages: 4,
  beforeTokens: 48200,
  afterTokens: 12400,
};

/**
 * Long failure text: mixed CJK, a fake provider URL and one unbroken ASCII path
 * long enough to force `break-words` to wrap instead of overflowing the card.
 */
const LONG_ERROR = [
  "压缩请求失败：远端 provider 在生成历史摘要时返回 400 Bad Request，本会话的历史未能压缩。",
  "cause: context_length_exceeded — 摘要请求共 214,873 token，超过模型 gpt-5-codex-preview-2026-11 的 200,000 上限。",
  "endpoint: https://api.example-provider.internal/v1/chat/completions (request_id=req_9f3c1a7be24d4c0e8b6a5d2f1c0b9a8e)",
  "trace: /Users/someone/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/compact-ux/yi-agent-rs/crates/yi-agent-app-server/src/compact_summary_prompt_with_a_really_long_file_name.rs:418",
  "hint: 可先 /clear 重开会话，或在设置里改用上下文窗口更大的模型后重试。",
].join("\n");

const BODIES: Record<Phase, CompactNoticeBody> = {
  running: { kind: "compact", phase: "running", startedAt: STARTED_AT },
  compacted: compactedBody(STATS),
  not_reduced: {
    kind: "compact",
    phase: "not_reduced",
    startedAt: STARTED_AT,
    finishedAt: STARTED_AT + 410,
  },
  failed: {
    kind: "compact",
    phase: "failed",
    startedAt: STARTED_AT,
    finishedAt: STARTED_AT + 2870,
    error: LONG_ERROR,
  },
};

/** The card itself. `onRetry` is a no-op here: the fixture only ever *shows* the button. */
function card(phase: Phase) {
  return <CompactCard body={BODIES[phase]} onRetry={() => {}} retryDisabled={false} />;
}

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

interface ProbeState {
  layout: Layout;
  phase: Phase;
  theme: Theme;
}

function Fixture() {
  const [state, setState] = useState<ProbeState>({
    layout: "gallery",
    phase: "running",
    theme: "dark",
  });

  const mutate = (patch: Partial<ProbeState>) => {
    flushSync(() => setState((old) => ({ ...old, ...patch })));
  };

  Object.assign(window, {
    compactCardProbe: {
      /**
       * Drive theme and layout in one call. `layout: "gallery"` shows all four
       * cards stacked; `"single"` narrows to `phase`, which is what a tight
       * viewport needs when one card is inspected on its own.
       */
      async set(opts: { theme?: Theme; layout?: Layout; phase?: Phase }): Promise<void> {
        if (opts.theme !== undefined) flushSync(() => applyTheme(opts.theme));

        const patch: Partial<ProbeState> = {};
        if (opts.theme !== undefined) patch.theme = opts.theme;
        if (opts.layout !== undefined) patch.layout = opts.layout;
        if (opts.phase !== undefined) patch.phase = opts.phase;
        if (Object.keys(patch).length > 0) mutate(patch);
        await afterFrame();
      },
      state(): ProbeState {
        return { ...state };
      },
      /** Resolved palette actually on `<html>`; `auto` never reaches it. */
      resolvedTheme(): string {
        return document.documentElement.dataset.theme ?? "";
      },
    },
  });

  const visible: Phase[] = state.layout === "single" ? [state.phase] : GALLERY;

  return (
    <div className="flex min-h-screen flex-col gap-1 bg-surface p-3">
      {visible.map((phase) => (
        <section key={phase} data-scenario={phase} className="flex min-w-0 flex-col">
          <p className="shrink-0 px-1 text-[11px] text-fg-subtle">{TITLES[phase]}</p>
          {card(phase)}
        </section>
      ))}
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
