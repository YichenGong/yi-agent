# 推理速度每秒刷新与瀑布流贴底滚动 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Throttle the live inference speed readout (`liveTokPerSec`) to refresh at most once per second across both the sidebar panel and bottom status bar, and make the sidebar inference waterfall stick to the bottom by default while pausing auto-follow when the user scrolls up.

**Architecture:** Throttle `liveTokPerSec` inside `InferenceTelemetryStore` (1000ms cadence, immediate display on first valid rate, immediate clear on window expiry or call completion) so `InferencePanel` and `StatusBar` stay strictly in sync without UI timers. Extract the waterfall container in `InferencePanel` into a `WaterfallStream` subcomponent powered by the existing `useStickToBottom` hook so listeners attach reliably on mount and follow both new lines and mid-line streaming growth.

**Tech Stack:** TypeScript, React 19, Vitest, Testing Library (jsdom).

## Global Constraints

- Keep `SAMPLE_INTERVAL_MS = 500`, `LIVE_WINDOW_MS = 500`, and waterfall streaming cadence unchanged.
- Keep `ThreadTelemetrySnapshot` field names and types unchanged; export `LIVE_RATE_REFRESH_INTERVAL_MS = 1000` from `desktop/src/lib/inferenceTelemetry.ts`.
- Keep `InferencePanel` and `StatusBar` consuming the single source of truth `snapshot.liveTokPerSec` (no independent UI timers).
- Reuse `desktop/src/lib/useStickToBottom.ts` with no new dependencies.
- Never commit directly on `main`; work in a worktree and run verification before finishing.
- Do not include `Co-Authored-By` lines in commit messages; use conventional commits.

---

### Task 1: Throttle `liveTokPerSec` to 1000ms in `InferenceTelemetryStore`

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:104-176,218-236,259-360,383-401`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: existing `LIVE_WINDOW_MS` (500), `ThreadState`, `computeLiveRate(state, now)` in `desktop/src/lib/inferenceTelemetry.ts`.
- Produces:
  - Exported constant `LIVE_RATE_REFRESH_INTERVAL_MS = 1000` in `desktop/src/lib/inferenceTelemetry.ts`.
  - Updated `InferenceTelemetryStore.snapshot(threadId)` returning `liveTokPerSec` throttled to `LIVE_RATE_REFRESH_INTERVAL_MS` with immediate first-value display and immediate reset on expiry / `onCallStarted` / `onCallCompleted` / `onTurnCompleted`.

- [ ] **Step 1: Write the failing unit tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

Append a new `describe` block at the end of `desktop/src/lib/inferenceTelemetry.test.ts`:

```ts
describe("InferenceTelemetryStore live rate 1s throttle", () => {
  it("shows the first live rate immediately, holds steady within 1000ms, and updates at 1000ms", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });

    // t=0: 100 ASCII chars => 25 tokens / 0.5s = 50 tok/s (shown immediately).
    store.onDelta("t1", "decode", "a".repeat(100));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(50, 6);

    // t=300ms (< 1000ms): 300 more ASCII chars arrive (window total 100 tokens => 200 tok/s),
    // but displayed rate stays held at 50 tok/s.
    clock.now = 300;
    store.onDelta("t1", "decode", "b".repeat(300));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(50, 6);

    // t=999ms (still < 1000ms): still held at 50 tok/s.
    clock.now = 999;
    store.onDelta("t1", "decode", "c".repeat(200));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(50, 6);

    // t=1000ms (>= 1000ms): refreshes to current 500ms window rate.
    // Arrivals in (500, 1000]: t=999 has 50 tokens + t=1000 has 50 tokens = 100 tokens / 0.5s = 200 tok/s.
    clock.now = 1000;
    store.onDelta("t1", "decode", "d".repeat(200));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(200, 6);
  });

  it("clears displayed live rate immediately when the 500ms window expires", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a".repeat(100));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(50, 6);

    // Even though < 1000ms since last display update, > 500ms with no delta clears liveTokPerSec.
    clock.now = 600;
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    // Next delta after expiry shows immediately without waiting another 1000ms.
    clock.now = 700;
    store.onDelta("t1", "decode", "b".repeat(200));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(100, 6);
  });

  it("clears liveTokPerSec immediately on onCallCompleted so settled turnAvg takes over", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a".repeat(100));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(50, 6);

    // Complete call only 200ms later: liveTokPerSec must clear immediately (no stale 50 tok/s).
    clock.now = 200;
    store.onCallCompleted("t1", {
      outputTokens: 300,
      decodeMs: 1500,
      ttftMs: 100,
      totalMs: 1600,
      aborted: false,
    });

    const snap = store.snapshot("t1");
    expect(snap.liveTokPerSec).toBeNull();
    expect(snap.turnAvgTokPerSec).toBeCloseTo(200, 6);
  });

  it("resets throttle timestamp on onCallStarted so a new call displays its first delta immediately", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "m" });
    store.onDelta("t1", "decode", "a".repeat(100));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(50, 6);

    clock.now = 200;
    store.onCallStarted("t1", { model: "m" });
    expect(store.snapshot("t1").liveTokPerSec).toBeNull();

    clock.now = 250;
    store.onDelta("t1", "decode", "b".repeat(200));
    expect(store.snapshot("t1").liveTokPerSec).toBeCloseTo(100, 6);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL on the new 1s throttle tests (`expected 200 to be close to 50`, `expected 50 to be null`, etc.).

- [ ] **Step 3: Implement the 1000ms live-rate throttle in `desktop/src/lib/inferenceTelemetry.ts`**

1. Export `LIVE_RATE_REFRESH_INTERVAL_MS`:
```ts
export const LIVE_WINDOW_MS = 500;
export const LIVE_RATE_REFRESH_INTERVAL_MS = 1000;
export const SAMPLE_INTERVAL_MS = 500;
```

2. Add display-throttle fields to `ThreadState` and initialize them to `null` in `createThreadState`:
```ts
  displayedLiveTokPerSec: number | null;
  lastLiveRateUpdateTs: number | null;
```
In `createThreadState(now)`:
```ts
    displayedLiveTokPerSec: null,
    lastLiveRateUpdateTs: null,
```

3. Reset those fields in `onTurnCompleted`, `onCallStarted`, and `onCallCompleted`:
- In `onTurnCompleted`:
```ts
    state.phase = "idle";
    state.arrivals = [];
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    this.notify();
```
- In `onCallStarted`:
```ts
    state.arrivals = [];
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
    state.lastSampleTs = this.now();
    this.notify();
```
- In `onCallCompleted` (right after pushing the settled sample and before `this.notify()`):
```ts
    // Clear live window and throttled display rate so the UI switches immediately
    // to the settled turnAvg/peak rate without waiting out the 1s display cadence.
    state.arrivals = [];
    state.displayedLiveTokPerSec = null;
    state.lastLiveRateUpdateTs = null;
```

4. Add `resolveDisplayedLiveRate` helper and use it in `snapshot`:
```ts
  private resolveDisplayedLiveRate(state: ThreadState, now: number): number | null {
    const raw = this.computeLiveRate(state, now);
    if (raw == null) {
      state.displayedLiveTokPerSec = null;
      state.lastLiveRateUpdateTs = null;
      return null;
    }
    if (
      state.displayedLiveTokPerSec == null ||
      state.lastLiveRateUpdateTs == null ||
      now - state.lastLiveRateUpdateTs >= LIVE_RATE_REFRESH_INTERVAL_MS
    ) {
      state.displayedLiveTokPerSec = raw;
      state.lastLiveRateUpdateTs = now;
    }
    return state.displayedLiveTokPerSec;
  }
```
And in `snapshot(threadId)`:
```ts
    const now = this.now();
    this.pruneArrivals(state, now);
    const liveTokPerSec = this.resolveDisplayedLiveRate(state, now);
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts src/App.test.tsx -t "推理速度"`
Expected: PASS (all existing + new throttle tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "feat(desktop): throttle live inference speed readout to 1s"
```

---

### Task 2: Make `InferencePanel` waterfall stick to bottom by default and pause on user scroll-up

**Files:**
- Modify: `desktop/src/components/InferencePanel.tsx:11-20,288-318,430-460`
- Test: `desktop/src/components/InferencePanel.test.tsx`

**Interfaces:**
- Consumes: `useStickToBottom` from `desktop/src/lib/useStickToBottom.ts`.
- Produces: Internal `WaterfallStream` subcomponent inside `desktop/src/components/InferencePanel.tsx` keeping `data-testid="inference-waterfall"` and all existing `data-channel` / class contracts intact.

- [ ] **Step 1: Write the failing unit tests in `desktop/src/components/InferencePanel.test.tsx`**

Add a helper for mocking jsdom scroll metrics (same pattern as `desktop/src/lib/useStickToBottom.test.ts`) and add tests for sticky-bottom waterfall behavior at the end of `desktop/src/components/InferencePanel.test.tsx`:

```ts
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
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx`
Expected: FAIL (`expected 400 to be 560` for mid-line append, and `expected 700 to be 120` because old code unconditionally yanked `scrollTop = scrollHeight`).

- [ ] **Step 3: Refactor waterfall in `desktop/src/components/InferencePanel.tsx` to use `WaterfallStream` + `useStickToBottom`**

1. Import `useStickToBottom` at the top of `desktop/src/components/InferencePanel.tsx`:
```ts
import { useStickToBottom } from "../lib/useStickToBottom";
```

2. Add the `WaterfallStream` subcomponent right above `InferencePanel`:
```tsx
function WaterfallStream({
  waterfall,
}: {
  waterfall: ThreadTelemetrySnapshot["waterfall"];
}) {
  const { t } = useI18n();
  const { ref, scrollToBottom, followIfAtBottom } = useStickToBottom();
  const didMountRef = useRef(false);
  const lastLine = waterfall.length > 0 ? waterfall[waterfall.length - 1] : null;
  const lastLineId = lastLine?.id ?? null;
  const lastLineLen = lastLine?.text.length ?? 0;

  // 默认贴底；流式新增行或同行追加折行时，仅在用户未向上浏览时继续贴底。
  useEffect(() => {
    if (!didMountRef.current) {
      didMountRef.current = true;
      scrollToBottom();
      return;
    }
    followIfAtBottom();
  }, [waterfall.length, lastLineId, lastLineLen, scrollToBottom, followIfAtBottom]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1">
      <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
        {t("inference.waterfall")}
      </div>
      <div
        ref={ref}
        data-testid="inference-waterfall"
        className="min-h-0 flex-1 overflow-y-auto rounded-md bg-surface/70 p-1 font-mono text-[10px] leading-4 text-fg-muted"
      >
        {waterfall.length === 0 ? (
          <div className="px-1 py-0.5 text-fg-faint">{t("inference.emptyHint")}</div>
        ) : (
          waterfall.map((line) => (
            <div
              key={line.id}
              data-channel={line.channel}
              className={`whitespace-pre-wrap break-all border-l-2 py-0.5 pl-2 ${CHANNEL_BORDER[line.channel]}`}
            >
              {line.text}
            </div>
          ))
        )}
      </div>
    </div>
  );
}
```

3. In `InferencePanel`:
- Remove the old `waterfallRef` and `useEffect(() => { const el = waterfallRef.current; if (el) el.scrollTop = el.scrollHeight; }, [snapshot.waterfall.length]);`.
- Replace the inline waterfall JSX block with `<WaterfallStream waterfall={snapshot.waterfall} />`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/components/StatusBar.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/InferencePanel.tsx desktop/src/components/InferencePanel.test.tsx
git commit -m "feat(desktop): stick inference waterfall to bottom unless user scrolls up"
```

---

### Task 3: Full Frontend Verification & CI Gate

**Files:**
- Test: `desktop/` full Vitest suite and TypeScript typecheck/build

- [ ] **Step 1: Run frontend tests and build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All tests PASS and production bundle builds cleanly.

- [ ] **Step 2: Run workspace CI gate**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: All 24 CI checks PASS.
