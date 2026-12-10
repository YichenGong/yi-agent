# Inference Prefill & Decode Side-by-Side Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Display Prefill and Decode speeds (`tok/s`) side-by-side in the inference sidebar without phase-badge flickering, retain the last measured speeds per thread across turns to avoid `--` placeholders, and hide the status-bar `tok/s` badge whenever no valid rate is available.

**Architecture:** Extend `InferenceTelemetryStore` to track per-thread `prefillTokPerSec` (estimated at first token from `prefill_est`, settled on call completion from `input_tokens ?? prefill_est` and `ttft_ms`) and `decodeTokPerSec` (live throttled rate falling back to turn average and last measured rate), preserving prior readings across `onTurnStarted` with deferred per-turn metric reset. Update `InferencePanel` to render a static two-column Prefill / Decode layout with no phase badge and no `--` placeholders, and update `StatusBar` + `App` so the bottom badge hides when `tokPerSec` is null/non-finite.

**Tech Stack:** TypeScript, React, Vitest, Testing Library (`desktop/`).

## Global Constraints

- **Per-thread retention only:** Last measured speeds are retained only within the same `threadId`; switching to an unmeasured thread shows the empty waiting state in the sidebar and hides the status-bar badge.
- **Single source of truth:** `InferencePanel` and `StatusBar` both read from `InferenceTelemetryStore.snapshot(threadId)`; no duplicate `useRef` speed caches in UI components.
- **Keep existing cadences:** `LIVE_WINDOW_MS = 500`, `LIVE_RATE_REFRESH_INTERVAL_MS = 1000`, `SAMPLE_INTERVAL_MS = 500`, and sticky waterfall scrolling remain unchanged.
- **No backend protocol changes:** Reuse `prefill_est` from `thread/inference/started` and `input_tokens`, `output_tokens`, `ttft_ms`, `decode_ms` from `thread/inference/completed`.
- **No new dependencies.**
- **Commit discipline:** Do not add `Co-Authored-By` lines; use conventional commits.

---

### Task 1: Store & Notification Router — Prefill Speed and Per-Thread Retention

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts:231-265`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: `thread/inference/started` (`params.prefill_est`), `thread/inference/completed` (`params.input_tokens`, `params.output_tokens`, `params.ttft_ms`, `params.decode_ms`, `params.aborted`).
- Produces:
  - `CallStartedPayload`: `{ model: string; prefillEst?: number | null }`
  - `ThreadTelemetrySnapshot`: adds `prefillTokPerSec: number | null` and `decodeTokPerSec: number | null`
  - `EMPTY_INFERENCE_SNAPSHOT`: includes `prefillTokPerSec: null`, `decodeTokPerSec: null`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

Add tests covering:
1. Prefill rate computed on first delta using `prefillEst / elapsed`, then overridden by authoritative `(inputTokens ?? prefillEst) / ttftMs` on `onCallCompleted`.
2. `decodeTokPerSec` reflects `liveTokPerSec` while streaming, `turnAvgTokPerSec` after completion, and retains the last measured rate across `onTurnStarted` and `onCallStarted`.
3. `onTurnStarted` preserves `model`, `prefillTokPerSec`, `decodeTokPerSec`, `lastTtftMs`, `lastOutputTokens`, `prefillMs`, `decodeMs`, `toolMs`, and resets per-turn accumulators cleanly when the new turn's first non-aborted call completes (or tool timing arrives) without summing across turns.
4. Aborted call or missing `outputTokens` does not wipe previously valid `prefillTokPerSec`, `decodeTokPerSec`, `lastTtftMs`, or `lastOutputTokens`.
5. Unmeasured `threadId` remains empty (no cross-thread leakage).

Also inspect any existing test in `inferenceTelemetry.test.ts` that asserts `onTurnStarted` clears `turnAvgTokPerSec` / `prefillMs` / `decodeMs` immediately, and update it to assert retention until the new turn settles.

```ts
  it("computes prefillTokPerSec on first delta from prefillEst and settles with authoritative inputTokens on completion", () => {
    let now = 1000;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 1000 });
    expect(store.snapshot("t1").prefillTokPerSec).toBeNull();

    now = 1250; // 250ms elapsed => 1000 / 0.25s = 4000 tok/s
    store.onDelta("t1", "text", "hello");
    const duringDecode = store.snapshot("t1");
    expect(duringDecode.prefillTokPerSec).toBeCloseTo(4000, 1);
    expect(duringDecode.lastTtftMs).toBe(250);
    expect(duringDecode.decodeTokPerSec).toBe(duringDecode.liveTokPerSec);

    now = 2250;
    store.onCallCompleted("t1", {
      inputTokens: 1200,
      outputTokens: 200,
      ttftMs: 300, // 1200 / 0.3s = 4000 tok/s
      decodeMs: 1000, // 200 / 1.0s = 200 tok/s
      totalMs: 1300,
      aborted: false,
    });
    const settled = store.snapshot("t1");
    expect(settled.prefillTokPerSec).toBeCloseTo(4000, 1);
    expect(settled.decodeTokPerSec).toBeCloseTo(200, 1);
    expect(settled.lastTtftMs).toBe(300);
  });

  it("retains last measured prefill/decode speeds within the same thread across turns and resets turn sums on new settlement", () => {
    let now = 0;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 800 });
    now = 200;
    store.onDelta("t1", "text", "a".repeat(100));
    now = 1200;
    store.onCallCompleted("t1", {
      inputTokens: 800,
      outputTokens: 150,
      ttftMs: 200,
      decodeMs: 1000,
      totalMs: 1200,
      aborted: false,
    });
    store.onTurnCompleted("t1");

    // Start turn 2: previous readings stay visible, no reset to null.
    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 600 });
    const waiting = store.snapshot("t1");
    expect(waiting.prefillTokPerSec).toBeCloseTo(4000, 1);
    expect(waiting.decodeTokPerSec).toBeCloseTo(150, 1);
    expect(waiting.lastTtftMs).toBe(200);
    expect(waiting.lastOutputTokens).toBe(150);
    expect(waiting.prefillMs).toBe(200);
    expect(waiting.decodeMs).toBe(1000);

    // Another unmeasured thread stays empty (no cross-thread leakage).
    const other = store.snapshot("t2");
    expect(other.prefillTokPerSec).toBeNull();
    expect(other.decodeTokPerSec).toBeNull();

    // Turn 2 settles: turn sums reflect only turn 2, not turn 1 + turn 2.
    now = 2000;
    store.onCallCompleted("t1", {
      inputTokens: 600,
      outputTokens: 300,
      ttftMs: 150,
      decodeMs: 1000,
      totalMs: 1150,
      aborted: false,
    });
    const turn2 = store.snapshot("t1");
    expect(turn2.prefillTokPerSec).toBeCloseTo(4000, 1);
    expect(turn2.decodeTokPerSec).toBeCloseTo(300, 1);
    expect(turn2.prefillMs).toBe(150);
    expect(turn2.decodeMs).toBe(1000);
    expect(turn2.turnAvgTokPerSec).toBeCloseTo(300, 1);
  });

  it("does not clear previous valid speeds on an aborted call", () => {
    let now = 0;
    const store = new InferenceTelemetryStore({ now: () => now, scheduleFrame: (cb) => cb() });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 500 });
    now = 100;
    store.onCallCompleted("t1", {
      inputTokens: 500,
      outputTokens: 100,
      ttftMs: 100,
      decodeMs: 500,
      totalMs: 600,
      aborted: false,
    });

    store.onCallStarted("t1", { model: "claude-x", prefillEst: 500 });
    now = 200;
    store.onCallCompleted("t1", {
      inputTokens: null,
      outputTokens: null,
      ttftMs: null,
      decodeMs: 0,
      totalMs: 100,
      aborted: true,
    });

    const snap = store.snapshot("t1");
    expect(snap.prefillTokPerSec).toBeCloseTo(5000, 1);
    expect(snap.decodeTokPerSec).toBeCloseTo(200, 1);
    expect(snap.lastTtftMs).toBe(100);
    expect(snap.lastOutputTokens).toBe(100);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL (missing `prefillTokPerSec` / `decodeTokPerSec` properties and `onTurnStarted` resets state).

- [ ] **Step 3: Implement store & router changes**

In `desktop/src/lib/inferenceTelemetry.ts`:
- Add `prefillTokPerSec: number | null` and `decodeTokPerSec: number | null` to `ThreadTelemetrySnapshot` and `EMPTY_INFERENCE_SNAPSHOT`.
- Add `prefillEst?: number | null` to `CallStartedPayload`.
- Add helper `positiveFinite(v: number | null | undefined): number | null`.
- Add to `ThreadState`:
  - `callStartedAt: number | null`
  - `currentPrefillEst: number | null`
  - `prefillMeasuredThisCall: boolean`
  - `prefillTokPerSec: number | null`
  - `lastDecodeTokPerSec: number | null`
  - `pendingTurnReset: boolean`
- Update `onTurnStarted(threadId)`:
  - If `existing` state exists, keep it in place, set `existing.pendingTurnReset = true`, reset `existing.arrivals = []`, `existing.displayedLiveTokPerSec = null`, `existing.lastLiveRateUpdateTs = null`, `existing.openLines = {}`, `existing.formatter.reset()`, and `this.notify()`.
  - If no `existing` state, create a fresh `ThreadState`.
- Update `onCallStarted(threadId, payload)`:
  - Record `state.callStartedAt = now`, `state.currentPrefillEst = positiveFinite(payload.prefillEst)`, `state.prefillMeasuredThisCall = false`.
  - Keep existing `prefillTokPerSec`, `lastDecodeTokPerSec`, `lastTtftMs`, `lastOutputTokens`, `prefillMs`, `decodeMs`, `toolMs`.
- Update `onDelta(threadId, channel, text)`:
  - On first delta of a call (`!state.prefillMeasuredThisCall`): mark `state.prefillMeasuredThisCall = true`; if `state.callStartedAt != null`, compute `elapsedMs = now - state.callStartedAt`; if `elapsedMs > 0 && state.currentPrefillEst != null`, compute `rate = state.currentPrefillEst / (elapsedMs / 1000)` and if `Number.isFinite(rate)` update `state.prefillTokPerSec = rate` and `state.lastTtftMs = elapsedMs`.
  - In `resolveDisplayedLiveRate`: when `state.displayedLiveTokPerSec` refreshes to a valid `raw`, also update `state.lastDecodeTokPerSec = raw` so a brief >500ms pause mid-stream still retains the latest measured decode rate.
- Add private helper `applyPendingTurnReset(state)`:
  - If `state.pendingTurnReset`: reset `state.prefillMs = 0`, `state.decodeMs = 0`, `state.toolMs = 0`, `state.turnSumOutputTokens = 0`, `state.turnSumDecodeMs = 0`, `state.peakTokPerSec = null`, `state.pendingTurnReset = false`.
- Update `onCallCompleted(threadId, payload)`:
  - Only update `state.lastTtftMs` if `ttftMs != null && Number.isFinite(ttftMs)`.
  - Only update `state.lastOutputTokens` and `state.lastEstimated` if `!aborted && (outputTokens != null || state.lastOutputTokens == null)`.
  - If `!aborted`:
    - Call `this.applyPendingTurnReset(state)`.
    - Compute authoritative prefill rate: `prefillTokens = positiveFinite(payload.inputTokens) ?? state.currentPrefillEst`; if `ttftMs != null && Number.isFinite(ttftMs) && ttftMs > 0 && prefillTokens != null`, compute `rate = prefillTokens / (ttftMs / 1000)` and if `Number.isFinite(rate)` set `state.prefillTokPerSec = rate`.
    - Existing `prefillMs`, `decodeMs`, `turnSumOutputTokens`, `turnSumDecodeMs`, `peakTokPerSec` updates.
    - Set `state.lastDecodeTokPerSec = settled` whenever `settled != null`.
- Update `onToolTiming(threadId, payload)`:
  - If `duration > 0`, call `this.applyPendingTurnReset(state)` before `state.toolMs += duration`.
- Update `snapshot(threadId)`:
  - Return `prefillTokPerSec: state.prefillTokPerSec` and `decodeTokPerSec: liveTokPerSec ?? turnAvgTokPerSec ?? state.lastDecodeTokPerSec`.

In `desktop/src/hooks/useNotificationRouter.ts`:
- Change line 237 to:
  ```ts
  store.onCallStarted(n.params.thread_id, {
    model: n.params.model,
    prefillEst: n.params.prefill_est,
  });
  ```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts desktop/src/hooks/useNotificationRouter.ts
git commit -m "feat(inference): track prefill tok/s and retain last speeds per thread"
```

---

### Task 2: Sidebar Panel — Side-by-Side Prefill / Decode & No `--` Placeholders

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/components/InferencePanel.tsx`
- Test: `desktop/src/components/InferencePanel.test.tsx`
- Test: `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes: `ThreadTelemetrySnapshot` (`prefillTokPerSec`, `decodeTokPerSec`, `peakTokPerSec`, `lastTtftMs`, `lastOutputTokens`, `lastEstimated`, `decodeMs`, `prefillMs`, `toolMs`, `model`, `samples`, `waterfall`).
- Produces:
  - `InferencePanel` test IDs:
    - `inference-prefill-tokps` (Prefill `RateReadout` when `prefillTokPerSec != null`, or `aria-label` with pending label when null)
    - `inference-tokps` (normal mode Decode `RateReadout`)
    - `inference-peak` (demo mode Decode `RateReadout`)
    - `inference-ttft` (TTFT readout under Prefill, omitted when `lastTtftMs == null`)
    - `inference-model` (rendered only when `snapshot.model != null`)
    - `inference-empty-hint` (empty state hint without `--`)
    - Removes `inference-phase` badge.

- [ ] **Step 1: Add i18n keys in `zh/shell.ts` and `en/shell.ts`**

Add `"inference.measuring"` to both message tables:
- `desktop/src/lib/i18n/messages/zh/shell.ts`: `"inference.measuring": "待测",`
- `desktop/src/lib/i18n/messages/en/shell.ts`: `"inference.measuring": "Pending",`

Run i18n test to ensure key parity:
`cd desktop && npx vitest run src/lib/i18n`

- [ ] **Step 2: Write/update failing tests in `desktop/src/components/InferencePanel.test.tsx` and `ThreadDetailPanel.test.tsx`**

Update fixture snapshots (`emptySnapshot`, `activeSnapshot`, and `ThreadDetailPanel.test.tsx`'s `snapshot`) to include `prefillTokPerSec` and `decodeTokPerSec`.

Update and add tests in `InferencePanel.test.tsx`:
1. Empty state renders `inference-empty-hint` and does **not** render `--` anywhere in the panel.
2. Active state renders `Prefill` (`inference-prefill-tokps`) and `Decode` (`inference-tokps`) side-by-side in a 2-column grid, shows model name, TTFT, proportion bar, and waterfall, and does **not** render `inference-phase`.
3. When one side (e.g., `decodeTokPerSec`) is `null` while `prefillTokPerSec` is present (or vice versa), the missing side shows the pending text (`Pending`) and never renders `--`.
4. Demo mode also renders Prefill (`inference-prefill-tokps`) and Peak Decode (`inference-peak`) side-by-side.
5. `MetaRow` omits missing fields and never renders `--`; when `lastEstimated` is true and `lastOutputTokens` is `null`, shows `~est` without `--`.

```ts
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
    expect(screen.getByTestId("inference-prefill-tokps").getAttribute("aria-label")).toBe("3200 tok/s");
    expect(screen.getByTestId("inference-tokps").getAttribute("aria-label")).toBe("42 tok/s");
    expect(screen.getByTestId("inference-ttft").textContent).toContain("320ms");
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
    expect(screen.getByTestId("inference-prefill-tokps").getAttribute("aria-label")).toBe("2500 tok/s");
    expect(screen.getByTestId("inference-tokps").textContent).toContain("Pending");
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
    expect(screen.queryByTestId("inference-ttft")).toBeNull();
  });
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/components/ThreadDetailPanel.test.tsx`
Expected: FAIL

- [ ] **Step 4: Implement `InferencePanel.tsx`**

In `desktop/src/components/InferencePanel.tsx`:
- Remove `PHASE_KEY` and the `inference-phase` badge from the top bar.
- Render `inference-model` only when `snapshot.model != null`.
- Update `RateReadout`: when `scaled == null`, render `<span className="text-xs font-sans text-fg-faint">{t("inference.measuring")}</span>` without `--` and without `tok/s`, and set `aria-label={t("inference.measuring")}`.
- Update `hasData`:
  ```ts
  const hasData =
    snapshot.model != null ||
    snapshot.prefillTokPerSec != null ||
    snapshot.decodeTokPerSec != null ||
    snapshot.liveTokPerSec != null ||
    snapshot.turnAvgTokPerSec != null ||
    snapshot.waterfall.length > 0;
  ```
- Render core readout area (both normal mode and demo mode) as a 2-column side-by-side grid (`grid grid-cols-2 gap-2` in normal mode, `grid grid-cols-2 gap-3` in demo mode):
  - Left card/column: `t("inference.prefill")` + `RateReadout` (`testId="inference-prefill-tokps"`, `rate={snapshot.prefillTokPerSec}`) + optional `TTFT` line (`data-testid="inference-ttft"`, rendered only when `snapshot.lastTtftMs != null`).
  - Right card/column: `demoMode ? t("inference.peakTokPerSec") : t("inference.decode")` + `RateReadout` (`testId={demoMode ? "inference-peak" : "inference-tokps"}`, `rate={decodeRate}` where `decodeRate = demoMode ? (snapshot.peakTokPerSec ?? snapshot.decodeTokPerSec) : snapshot.decodeTokPerSec`).
- Update `MetaRow`:
  - Render output tokens item only when `snapshot.lastOutputTokens != null || snapshot.lastEstimated`; if `snapshot.lastOutputTokens != null`, render `data-testid="inference-output-tokens"`; if `snapshot.lastEstimated`, render `data-testid="inference-estimated"`. Never render `--`.
  - Render pure inference duration item only when `snapshot.decodeMs > 0`.
  - If neither item is present, return `null`.
- Empty state (`!hasData`): render only the waiting hint (`data-testid="inference-empty-hint"`), removing the large `--` line.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/components/ThreadDetailPanel.test.tsx`
Expected: PASS

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/InferencePanel.tsx desktop/src/components/InferencePanel.test.tsx desktop/src/components/ThreadDetailPanel.test.tsx desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(inference): show prefill and decode speeds side by side without empty dashes"
```

---

### Task 3: Status Bar — Hide `-- tok/s` Badge When Rate Is Unavailable

**Files:**
- Modify: `desktop/src/components/StatusBar.tsx:56-97`
- Modify: `desktop/src/App.tsx:6370-6383`
- Test: `desktop/src/components/StatusBar.test.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `ThreadTelemetrySnapshot.decodeTokPerSec`, `StatusBar` `inferenceBadge` prop (`{ tokPerSec: number | null; active: boolean; onClick: () => void } | null`).
- Produces: `InferenceBadge` returns `null` whenever `tokPerSec == null || !Number.isFinite(tokPerSec)`.

- [ ] **Step 1: Update failing tests in `StatusBar.test.tsx` and `App.test.tsx`**

In `desktop/src/components/StatusBar.test.tsx`:
- Update the test around line 323 so that when `tokPerSec` is `null` (or `NaN` / `Infinity`), `screen.queryByTestId("inference-badge")` is `null` and `screen.queryByText("tok/s")` is `null`.

```ts
    it("omits the badge when tokPerSec is null or non-finite instead of rendering -- tok/s", () => {
      const onClick = vi.fn();
      const { rerender } = render(
        bar({ ...base, inferenceBadge: { tokPerSec: null, active: false, onClick } }),
      );
      expect(screen.queryByTestId("inference-badge")).toBeNull();
      expect(screen.queryByText("tok/s")).toBeNull();

      rerender(bar({ ...base, inferenceBadge: { tokPerSec: Number.NaN, active: false, onClick } }));
      expect(screen.queryByTestId("inference-badge")).toBeNull();

      rerender(bar({ ...base, inferenceBadge: { tokPerSec: Number.POSITIVE_INFINITY, active: false, onClick } }));
      expect(screen.queryByTestId("inference-badge")).toBeNull();
    });
```

In `desktop/src/App.test.tsx` (around lines 12199–12310):
- Update "开关打开后..." test: before any telemetry arrives, `screen.queryByTestId("inference-badge")` is `null` (no `-- tok/s` in status bar), while the detail panel still exposes the 「推理速度」 tab; once telemetry produces a valid speed, `inference-badge` appears with the numeric rate, clicking it opens the 「推理速度」 tab, and starting a new turn (`turn/started`) retains the last measured rate without disappearing or showing `-- tok/s`.
- Update "忽略别的会话的推理帧" test: open the detail panel via `会话详情面板` -> `推理速度` tab (since `t1` has no measured rate yet so `inference-badge` is hidden), send frames for `t2`, and assert `screen.queryByTestId("inference-model")` is `null` (not `--`).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/StatusBar.test.tsx`
Expected: FAIL (`inference-badge` still renders `-- tok/s` for `null`).

- [ ] **Step 3: Implement `StatusBar.tsx` and `App.tsx`**

In `desktop/src/components/StatusBar.tsx` (`InferenceBadge`):
```tsx
function InferenceBadge({
  tokPerSec,
  active,
  onClick,
}: {
  tokPerSec: number | null;
  active: boolean;
  onClick: () => void;
}) {
  const { t } = useI18n();
  if (tokPerSec == null || !Number.isFinite(tokPerSec)) return null;
  const value = Math.max(0, tokPerSec);
  const fractionDigits = value < 10 ? 1 : 0;
  const scaled = Math.round(value * 10 ** fractionDigits);

  return (
    <button
      type="button"
      data-testid="inference-badge"
      aria-label={`${formatRate(value)} ${t("inference.tokPerSec")}`}
      onClick={onClick}
      className="inline-flex cursor-pointer items-center gap-1 rounded px-1 font-mono hover:text-fg"
    >
      {active && (
        <span
          data-inference-pulse=""
          aria-hidden="true"
          className="inline-block size-1.5 animate-pulse rounded-full bg-emerald-500"
        />
      )}
      <span aria-hidden="true" className="inline-flex items-baseline gap-0.5">
        <RollingNumber value={scaled} fractionDigits={fractionDigits} />
        <span className="text-fg-subtle">{t("inference.tokPerSec")}</span>
      </span>
    </button>
  );
}
```

In `desktop/src/App.tsx`:
```tsx
              inferenceBadge={
                inferenceTelemetryEnabled && activeSide === null
                  ? {
                      tokPerSec: telemetrySnapshot?.decodeTokPerSec ?? null,
                      active:
                        (telemetrySnapshot?.liveTokPerSec ?? null) !== null &&
                        telemetrySnapshot?.phase !== "idle",
                      onClick: openInferenceTab,
                    }
                  : null
              }
```

- [ ] **Step 4: Run full frontend test suite and production build**

Run: `cd desktop && npm test && npm run build`
Expected: All tests PASS and `npm run build` exits 0 with no TypeScript errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/StatusBar.tsx desktop/src/components/StatusBar.test.tsx desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(statusbar): hide inference speed badge when no valid rate exists"
```
