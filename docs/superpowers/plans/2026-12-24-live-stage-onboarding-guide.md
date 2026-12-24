# Live Stage Onboarding Guide Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a dismissible, re-openable inline onboarding guide card to the Live Stage (`LivePreviewPanel`) with a 3-step quick-start walkthrough, copyable prompt example, `localStorage` seen-state persistence, and full `zh-CN` / `en` localization.

**Architecture:** Extract `localStorage` seen-state helpers into `desktop/src/lib/liveStageGuide.ts` (mirroring `kanbanGuide.ts`), render the inline guide card as a standalone `LiveStageGuideCard` component using semantic theme tokens, and wire it into `LivePreviewPanel` below the control/playback bars with a persistent "使用说明" / "Guide" toggle button in the top toolbar.

**Tech Stack:** React 19, TypeScript, Tailwind CSS (semantic tokens), Vitest, `@testing-library/react`.

## Global Constraints

- Pure frontend change: do not modify any Rust crate or RPC protocol.
- Persist seen state only in `localStorage` under key `"yi-agent.liveStage.guide.seen"` with value `"v1"` (never write to `preferences.json`).
- All colors must use semantic tokens (`bg-surface`, `bg-raised`, `bg-panel`, `border-line`, `text-fg`, `text-fg-muted`, `text-fg-subtle`); no hardcoded hex/rgb values so light/dark/auto themes work automatically.
- All user-visible strings must be defined in both `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts` and pass `i18nCoverage.test.ts`.
- Top toolbar re-open button must be labeled `使用说明` in `zh-CN` and `Guide` in `en`.
- When implementation is complete, update `docs/project-management/desktop.md` and `docs/project-management/README.md` in the same branch.

---

### Task 1: Add `localStorage` seen-state helpers (`liveStageGuide.ts`)

**Files:**
- Create: `desktop/src/lib/liveStageGuide.ts`
- Test: `desktop/src/lib/liveStageGuide.test.ts`

**Interfaces:**
- Consumes: none
- Produces:
  - `LIVE_STAGE_GUIDE_STORAGE_KEY = "yi-agent.liveStage.guide.seen"`
  - `LIVE_STAGE_GUIDE_VERSION = "v1"`
  - `export interface StorageLike { getItem(key: string): string | null; setItem(key: string, value: string): void; }`
  - `export function hasSeenLiveStageGuide(storage?: StorageLike | null): boolean`
  - `export function markLiveStageGuideSeen(storage?: StorageLike | null): void`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/liveStageGuide.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  LIVE_STAGE_GUIDE_STORAGE_KEY,
  LIVE_STAGE_GUIDE_VERSION,
  hasSeenLiveStageGuide,
  markLiveStageGuideSeen,
  type StorageLike,
} from "./liveStageGuide";

function makeMemoryStorage(initial: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => {
      map.set(k, v);
    },
  };
}

describe("liveStageGuide storage", () => {
  it("returns false when unseen and true after marking seen", () => {
    const storage = makeMemoryStorage();
    expect(hasSeenLiveStageGuide(storage)).toBe(false);
    markLiveStageGuideSeen(storage);
    expect(storage.getItem(LIVE_STAGE_GUIDE_STORAGE_KEY)).toBe(LIVE_STAGE_GUIDE_VERSION);
    expect(hasSeenLiveStageGuide(storage)).toBe(true);
  });

  it("treats mismatched version values as unseen", () => {
    const storage = makeMemoryStorage({ [LIVE_STAGE_GUIDE_STORAGE_KEY]: "v0" });
    expect(hasSeenLiveStageGuide(storage)).toBe(false);
  });

  it("degrades safely when storage is null or throws", () => {
    expect(hasSeenLiveStageGuide(null)).toBe(false);
    expect(() => markLiveStageGuideSeen(null)).not.toThrow();

    const broken: StorageLike = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(hasSeenLiveStageGuide(broken)).toBe(false);
    expect(() => markLiveStageGuideSeen(broken)).not.toThrow();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/liveStageGuide.test.ts`
Expected: FAIL because `./liveStageGuide` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/lib/liveStageGuide.ts`**

Create `desktop/src/lib/liveStageGuide.ts`:

```ts
export const LIVE_STAGE_GUIDE_STORAGE_KEY = "yi-agent.liveStage.guide.seen";
export const LIVE_STAGE_GUIDE_VERSION = "v1";

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function defaultStorage(): StorageLike | null {
  try {
    return typeof globalThis !== "undefined" && "localStorage" in globalThis
      ? globalThis.localStorage
      : null;
  } catch {
    return null;
  }
}

export function hasSeenLiveStageGuide(storage?: StorageLike | null): boolean {
  const s = storage === undefined ? defaultStorage() : storage;
  if (!s) return false;
  try {
    return s.getItem(LIVE_STAGE_GUIDE_STORAGE_KEY) === LIVE_STAGE_GUIDE_VERSION;
  } catch {
    return false;
  }
}

export function markLiveStageGuideSeen(storage?: StorageLike | null): void {
  const s = storage === undefined ? defaultStorage() : storage;
  if (!s) return;
  try {
    s.setItem(LIVE_STAGE_GUIDE_STORAGE_KEY, LIVE_STAGE_GUIDE_VERSION);
  } catch {
    // 隐私模式或配额受限时静默降级，不阻塞引导关闭。
  }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/liveStageGuide.test.ts`
Expected: PASS (3 passed).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/liveStageGuide.ts desktop/src/lib/liveStageGuide.test.ts
git commit -m "feat(desktop): add localStorage seen-state helper for live stage guide"
```

---

### Task 2: Add paired zh-CN and en i18n keys for Live Stage guide

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts` (insert after `app.preview.frameTitle`)
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts` (insert after `app.preview.frameTitle`)
- Test: `desktop/src/lib/i18n/i18nCoverage.test.ts`

**Interfaces:**
- Consumes: existing i18n message tables in `desktop/src/lib/i18n/messages/{zh,en}/shell.ts`
- Produces: i18n keys `app.preview.guide.button`, `app.preview.guide.title`, `app.preview.guide.close`, `app.preview.guide.step1Title`, `app.preview.guide.step1Body`, `app.preview.guide.step2Title`, `app.preview.guide.step2Body`, `app.preview.guide.step3Title`, `app.preview.guide.step3Body`, `app.preview.guide.promptLabel`, `app.preview.guide.promptText`, `app.preview.guide.copy`, `app.preview.guide.copied`, `app.preview.guide.gotIt`.

- [ ] **Step 1: Add Chinese keys to `desktop/src/lib/i18n/messages/zh/shell.ts`**

Immediately after `"app.preview.frameTitle": "实时演播台画面",`, add:

```ts
  "app.preview.guide.button": "使用说明",
  "app.preview.guide.title": "快速上手实时演播台",
  "app.preview.guide.close": "关闭使用说明",
  "app.preview.guide.step1Title": "连上本地页面",
  "app.preview.guide.step1Body":
    "让 AI 启动项目 dev server（会自动探测本机地址），或在上方地址栏手动填入 http://localhost:...",
  "app.preview.guide.step2Title": "边改边看",
  "app.preview.guide.step2Body":
    "AI 修改文件后画面自动刷新；可按需切换视口宽度，或点击「演示加宽」放大舞台。",
  "app.preview.guide.step3Title": "时间轴回放",
  "app.preview.guide.step3Body":
    "每次文件变更自动留快照，支持拖动进度条或自动回放历史画面、点击文件名跳 Git Diff，随时点「回到 LIVE」切回最新。",
  "app.preview.guide.promptLabel": "试试对 AI 说",
  "app.preview.guide.promptText":
    "帮我启动这个项目的本地 dev server，方便我在右侧实时演播台里预览效果。",
  "app.preview.guide.copy": "复制",
  "app.preview.guide.copied": "已复制",
  "app.preview.guide.gotIt": "知道了",
```

- [ ] **Step 2: Add English keys to `desktop/src/lib/i18n/messages/en/shell.ts`**

Immediately after `"app.preview.frameTitle": "Live Stage frame",`, add:

```ts
  "app.preview.guide.button": "Guide",
  "app.preview.guide.title": "Quick start: Live Stage",
  "app.preview.guide.close": "Close guide",
  "app.preview.guide.step1Title": "Connect a local page",
  "app.preview.guide.step1Body":
    "Ask AI to start your dev server (auto-detected), or enter http://localhost:... in the address bar above.",
  "app.preview.guide.step2Title": "Live preview as you edit",
  "app.preview.guide.step2Body":
    "The preview reloads after file edits. Switch viewport presets or toggle Demo width for a wider stage.",
  "app.preview.guide.step3Title": "Timeline replay",
  "app.preview.guide.step3Body":
    "Each file change saves a snapshot. Scrub or auto-replay history, click files to open Git Diff, or return to LIVE anytime.",
  "app.preview.guide.promptLabel": "Try asking AI",
  "app.preview.guide.promptText":
    "Start this project's local dev server so I can preview it in the Live Stage panel.",
  "app.preview.guide.copy": "Copy",
  "app.preview.guide.copied": "Copied",
  "app.preview.guide.gotIt": "Got it",
```

- [ ] **Step 3: Run i18n coverage test and typecheck**

Run: `cd desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts src/lib/i18n/i18n.test.tsx && npx tsc --noEmit`
Expected: PASS with zero type errors and zero missing/unmatched i18n keys.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add zh/en i18n copy for live stage guide"
```

---

### Task 3: Build `LiveStageGuideCard` component

**Files:**
- Create: `desktop/src/components/LiveStageGuideCard.tsx`
- Test: `desktop/src/components/LiveStageGuideCard.test.tsx`

**Interfaces:**
- Consumes: `useI18n` from `../lib/i18n`, `app.preview.guide.*` keys from Task 2
- Produces:
  - `export interface LiveStageGuideCardProps { onDismiss: () => void; }`
  - `export function LiveStageGuideCard({ onDismiss }: LiveStageGuideCardProps): JSX.Element`

- [ ] **Step 1: Write the failing component tests**

Create `desktop/src/components/LiveStageGuideCard.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider, type UiLanguage } from "../lib/i18n";
import { LiveStageGuideCard } from "./LiveStageGuideCard";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function renderCard(onDismiss = vi.fn(), language: UiLanguage = "zh-CN") {
  const utils = render(
    <I18nProvider language={language}>
      <LiveStageGuideCard onDismiss={onDismiss} />
    </I18nProvider>,
  );
  return { ...utils, onDismiss };
}

describe("LiveStageGuideCard", () => {
  it("renders title, three steps, and example prompt in zh-CN", () => {
    renderCard();
    expect(screen.getByTestId("live-stage-guide-card")).toBeTruthy();
    expect(screen.getByText("快速上手实时演播台")).toBeTruthy();
    expect(screen.getByText("连上本地页面")).toBeTruthy();
    expect(screen.getByText("边改边看")).toBeTruthy();
    expect(screen.getByText("时间轴回放")).toBeTruthy();
    expect(screen.getByTestId("live-stage-guide-prompt").textContent).toContain("dev server");
  });

  it("renders localized English copy when language is en", () => {
    renderCard(vi.fn(), "en");
    expect(screen.getByText("Quick start: Live Stage")).toBeTruthy();
    expect(screen.getByText("Connect a local page")).toBeTruthy();
    expect(screen.getByText("Live preview as you edit")).toBeTruthy();
    expect(screen.getByText("Timeline replay")).toBeTruthy();
    expect(screen.getByTestId("live-stage-guide-dismiss").textContent).toBe("Got it");
  });

  it("invokes onDismiss from both the close icon and the Got it button", () => {
    const onDismiss = vi.fn();
    renderCard(onDismiss);
    fireEvent.click(screen.getByTestId("live-stage-guide-close"));
    fireEvent.click(screen.getByTestId("live-stage-guide-dismiss"));
    expect(onDismiss).toHaveBeenCalledTimes(2);
  });

  it("copies the example prompt and shows transient copied feedback", async () => {
    vi.useFakeTimers();
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });

    renderCard();
    const copyBtn = screen.getByTestId("live-stage-guide-copy");
    expect(copyBtn.textContent).toBe("复制");

    await act(async () => {
      fireEvent.click(copyBtn);
      await Promise.resolve();
    });

    expect(writeText).toHaveBeenCalledWith(
      "帮我启动这个项目的本地 dev server，方便我在右侧实时演播台里预览效果。",
    );
    expect(copyBtn.textContent).toBe("已复制");

    act(() => {
      vi.advanceTimersByTime(1500);
    });
    expect(copyBtn.textContent).toBe("复制");
  });

  it("does not throw when clipboard is unavailable or rejects", async () => {
    const writeText = vi.fn().mockRejectedValue(new Error("denied"));
    vi.stubGlobal("navigator", { clipboard: { writeText } });

    renderCard();
    const copyBtn = screen.getByTestId("live-stage-guide-copy");

    await act(async () => {
      fireEvent.click(copyBtn);
      await Promise.resolve();
    });

    expect(copyBtn.textContent).toBe("复制");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/LiveStageGuideCard.test.tsx`
Expected: FAIL because `./LiveStageGuideCard` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/components/LiveStageGuideCard.tsx`**

Create `desktop/src/components/LiveStageGuideCard.tsx`:

```tsx
import { useEffect, useRef, useState } from "react";
import { useI18n, type MessageKey } from "../lib/i18n";

export interface LiveStageGuideCardProps {
  onDismiss: () => void;
}

const STEPS: Array<{ num: number; titleKey: MessageKey; bodyKey: MessageKey }> = [
  {
    num: 1,
    titleKey: "app.preview.guide.step1Title",
    bodyKey: "app.preview.guide.step1Body",
  },
  {
    num: 2,
    titleKey: "app.preview.guide.step2Title",
    bodyKey: "app.preview.guide.step2Body",
  },
  {
    num: 3,
    titleKey: "app.preview.guide.step3Title",
    bodyKey: "app.preview.guide.step3Body",
  },
];

export function LiveStageGuideCard({ onDismiss }: LiveStageGuideCardProps) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
      }
    };
  }, []);

  const promptText = t("app.preview.guide.promptText");

  const handleCopy = () => {
    const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
    if (!clipboard?.writeText) return;
    void clipboard
      .writeText(promptText)
      .then(() => {
        setCopied(true);
        if (timerRef.current !== null) clearTimeout(timerRef.current);
        timerRef.current = setTimeout(() => {
          setCopied(false);
          timerRef.current = null;
        }, 1500);
      })
      .catch(() => {});
  };

  return (
    <section
      data-testid="live-stage-guide-card"
      role="region"
      aria-label={t("app.preview.guide.title")}
      className="border-b border-line bg-surface px-2.5 py-2 text-xs text-fg"
    >
      <div className="flex flex-col gap-2 rounded-lg border border-line bg-raised/60 p-2.5">
        <div className="flex items-center justify-between gap-2">
          <span className="font-medium text-fg">{t("app.preview.guide.title")}</span>
          <button
            type="button"
            data-testid="live-stage-guide-close"
            aria-label={t("app.preview.guide.close")}
            title={t("app.preview.guide.close")}
            onClick={onDismiss}
            className="shrink-0 rounded px-1 py-0.5 text-[11px] text-fg-subtle hover:bg-panel hover:text-fg"
          >
            <span aria-hidden="true">✕</span>
          </button>
        </div>

        <ol className="flex flex-col gap-1.5">
          {STEPS.map((step) => (
            <li key={step.num} className="flex items-start gap-2">
              <span
                aria-hidden="true"
                className="mt-0.5 flex size-4 shrink-0 items-center justify-center rounded-full border border-line bg-panel font-mono text-[10px] text-fg-muted"
              >
                {step.num}
              </span>
              <div className="min-w-0 flex-1 leading-relaxed">
                <div className="text-[11px] font-medium text-fg">{t(step.titleKey)}</div>
                <div className="text-[10px] text-fg-subtle">{t(step.bodyKey)}</div>
              </div>
            </li>
          ))}
        </ol>

        <div className="rounded border border-line bg-panel p-2">
          <div className="mb-1 flex items-center justify-between gap-2">
            <span className="text-[10px] text-fg-subtle">
              {t("app.preview.guide.promptLabel")}
            </span>
            <button
              type="button"
              data-testid="live-stage-guide-copy"
              onClick={handleCopy}
              className="shrink-0 rounded border border-line bg-surface px-1.5 py-0.5 text-[10px] text-fg-muted hover:text-fg"
            >
              {copied ? t("app.preview.guide.copied") : t("app.preview.guide.copy")}
            </button>
          </div>
          <p
            data-testid="live-stage-guide-prompt"
            className="select-all text-[11px] leading-relaxed text-fg-muted"
          >
            {promptText}
          </p>
        </div>

        <div className="flex justify-end">
          <button
            type="button"
            data-testid="live-stage-guide-dismiss"
            onClick={onDismiss}
            className="rounded border border-line-strong bg-panel px-2.5 py-1 text-[11px] font-medium text-fg hover:bg-surface"
          >
            {t("app.preview.guide.gotIt")}
          </button>
        </div>
      </div>
    </section>
  );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/LiveStageGuideCard.test.tsx`
Expected: PASS (5 passed).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/LiveStageGuideCard.tsx desktop/src/components/LiveStageGuideCard.test.tsx
git commit -m "feat(desktop): add LiveStageGuideCard inline onboarding component"
```

---

### Task 4: Wire `LiveStageGuideCard` and toolbar toggle into `LivePreviewPanel`

**Files:**
- Modify: `desktop/src/components/LivePreviewPanel.tsx`
- Test: `desktop/src/components/LivePreviewPanel.test.tsx`

**Interfaces:**
- Consumes:
  - `hasSeenLiveStageGuide`, `markLiveStageGuideSeen` from `../lib/liveStageGuide` (Task 1)
  - `LiveStageGuideCard` from `./LiveStageGuideCard` (Task 3)
  - `app.preview.guide.button` from `../lib/i18n` (Task 2)
- Produces:
  - Toolbar button `[data-testid="preview-guide-toggle"]` with `aria-pressed={guideOpen}` and text `使用说明` / `Guide`
  - Inline `<LiveStageGuideCard onDismiss={dismissGuide} />` rendered between the playback bar and `[data-testid="preview-canvas"]`

- [ ] **Step 1: Add failing tests to `desktop/src/components/LivePreviewPanel.test.tsx`**

In `desktop/src/components/LivePreviewPanel.test.tsx`:
1. In `afterEach`, also clear `localStorage.clear()` so test cases do not leak seen-state across runs.
2. Add a new `describe("LiveStageGuide integration", ...)` block at the bottom of the file:

```tsx
describe("LiveStageGuide integration", () => {
  it("shows the guide card by default on first visit and persists dismissal", () => {
    localStorage.clear();
    const { unmount } = renderPanel(makeState({ url: "" }));

    expect(screen.getByTestId("live-stage-guide-card")).toBeTruthy();
    const toggle = screen.getByTestId("preview-guide-toggle");
    expect(toggle.textContent).toBe("使用说明");
    expect(toggle.getAttribute("aria-pressed")).toBe("true");

    fireEvent.click(screen.getByTestId("live-stage-guide-dismiss"));
    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(localStorage.getItem("yi-agent.liveStage.guide.seen")).toBe("v1");

    unmount();

    renderPanel(makeState({ url: "" }));
    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    expect(screen.getByTestId("preview-guide-toggle").getAttribute("aria-pressed")).toBe("false");
  });

  it("can be reopened and collapsed via the toolbar button at any time", () => {
    localStorage.setItem("yi-agent.liveStage.guide.seen", "v1");
    renderPanel(makeState());

    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    const toggle = screen.getByTestId("preview-guide-toggle");
    expect(toggle.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(toggle);
    expect(screen.getByTestId("live-stage-guide-card")).toBeTruthy();
    expect(toggle.getAttribute("aria-pressed")).toBe("true");

    fireEvent.click(toggle);
    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
  });
});
```

- [ ] **Step 2: Run test to verify the new tests fail**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx`
Expected: FAIL on the 2 new `LiveStageGuide integration` tests (missing `preview-guide-toggle` and `live-stage-guide-card`).

- [ ] **Step 3: Wire guide state, toolbar button, and card into `desktop/src/components/LivePreviewPanel.tsx`**

1. Import `hasSeenLiveStageGuide, markLiveStageGuideSeen` from `"../lib/liveStageGuide"` and `LiveStageGuideCard` from `"./LiveStageGuideCard"`.
2. Inside `LivePreviewPanel`, add state and callbacks:

```tsx
  const [guideOpen, setGuideOpen] = useState<boolean>(() => !hasSeenLiveStageGuide());

  const dismissGuide = () => {
    markLiveStageGuideSeen();
    setGuideOpen(false);
  };

  const toggleGuide = () => {
    setGuideOpen((prev) => {
      if (prev) {
        markLiveStageGuideSeen();
        return false;
      }
      return true;
    });
  };
```

3. In the second row of the top service control bar (right next to `preview-demo-width` inside `<div className="ml-auto flex items-center gap-1">`), add:

```tsx
            <button
              type="button"
              data-testid="preview-guide-toggle"
              aria-pressed={guideOpen}
              onClick={toggleGuide}
              className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
                guideOpen
                  ? "bg-raised text-fg"
                  : "text-fg-subtle hover:text-fg-muted"
              }`}
            >
              {t("app.preview.guide.button")}
            </button>
```

4. Immediately before `{/* ── 3. 主预览画布 ── */}`, render:

```tsx
      {guideOpen && <LiveStageGuideCard onDismiss={dismissGuide} />}
```

- [ ] **Step 4: Run `LivePreviewPanel.test.tsx` and verify all tests pass**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx`
Expected: PASS (all existing tests + 2 new tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/LivePreviewPanel.tsx desktop/src/components/LivePreviewPanel.test.tsx
git commit -m "feat(desktop): integrate inline guide card and toggle into LivePreviewPanel"
```

---

### Task 5: Update project-management docs and run full desktop verification

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: completed changes from Tasks 1–4
- Produces: updated project progress record with verifiable criteria and incremented `desktop` module count

- [ ] **Step 1: Run full desktop verification suite**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run && npm run build
```
Expected: All type checks, unit tests, and production bundle build succeed with exit code 0.

- [ ] **Step 2: Update `docs/project-management/desktop.md` and `docs/project-management/README.md`**

- In `docs/project-management/desktop.md`, add a new `[x]` entry under the Live Stage section (or at the end of the file matching recent entries) documenting `liveStageGuide.ts`, `LiveStageGuideCard.tsx`, `LivePreviewPanel.tsx` integration, i18n keys, spec/plan links, and exact test commands.
- In `docs/project-management/README.md`, increment the `desktop` row completed/total counts by `+1` and append the links to `[实时演播台新手引导 spec](../superpowers/specs/2026-12-24-live-stage-onboarding-guide-design.md)` and `[plan](../superpowers/plans/2026-12-24-live-stage-onboarding-guide.md)`.

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(pm): record live stage onboarding guide completion"
```
