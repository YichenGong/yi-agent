# Mobile Connect & Cache-Hit Stage 1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cut mobile startup handshake from 7–8 serial RPC round-trips down to 2, mark the status bar connected right after `initialize`, eliminate the cold-start `resumeHints` race via a synchronous metadata index, and emit a structured console timing summary per handshake.

**Architecture:** All changes live in `desktop/src/` with zero backend RPC protocol modifications. We add two pure, zero-React modules (`contentMetaIndex.ts` for synchronous `localStorage` metadata mirroring and `handshakePerf.ts` for timing telemetry), wire cache-scope cleanup in `cacheScope.ts`, refactor `useHandshakeRecovery.ts` into a two-phase handshake (`initialize` → concurrent metadata fetches + immediate `setStatus("connected")`), and wire `listSynced` guardrails + index updates into `App.tsx` and `useNotificationRouter.ts`.

**Tech Stack:** TypeScript, React 19, Vitest (`cd desktop && npx vitest run ...`), Vite (`cd desktop && npm run build`).

## Global Constraints

- Work strictly inside the isolated worktree `.worktrees/mobile-connect-stage1` (branch `feat/mobile-connect-stage1`). Never modify `main` directly.
- Zero backend RPC protocol changes: no new RPC methods, no required new fields, 100% compatible with older desktop hosts and desktop local mode.
- No UI changes for telemetry: performance summary is printed only via `console.info("[perf:handshake]", JSON.stringify(summary))`.
- Keep all existing tests green (`cd desktop && npm test` and `cd desktop && npm run build`).
- Never include `Co-Authored-By:` lines in commit messages; use conventional commits.

---

### Task 1: Synchronous Content Metadata Index (`contentMetaIndex.ts`)

**Files:**
- Create: `desktop/src/lib/contentMetaIndex.ts`
- Create: `desktop/src/lib/contentMetaIndex.test.ts`
- Modify: `desktop/src/lib/cacheScope.ts`
- Modify: `desktop/src/lib/cacheScope.test.ts`

**Interfaces:**
- Consumes: `StorageLike` from `./remoteConfig`, `ContentEntry` from `./contentStore`.
- Produces:
  - `CONTENT_META_INDEX_KEY = "yi-agent.contentMetaIndex"`
  - `DESKTOP_CONTENT_META_INDEX_KEY = "yi-agent.desktop.contentMetaIndex"`
  - `CONTENT_META_INDEX_MAX_ENTRIES = 20`
  - `ContentMetaItem`: `{ threadId: string; savedAt: number; lastServerItemId: string | null; trimmed: boolean; contentEpoch: number | null }`
  - `contentMetaKeyFor(desktop: boolean): string`
  - `toContentMetaItem(entry: Pick<ContentEntry, "threadId" | "savedAt" | "lastServerItemId" | "trimmed" | "contentEpoch">): ContentMetaItem`
  - `readContentMetaIndex(storage: StorageLike | undefined, key?: string): ContentMetaItem[]`
  - `writeContentMetaIndex(storage: StorageLike | undefined, entries: Iterable<ContentMetaItem>, key?: string): void`
  - `removeContentMetaIndex(storage: StorageLike | undefined, key?: string): void`

- [ ] **Step 1: Write failing tests for `contentMetaIndex.ts`**

Create `desktop/src/lib/contentMetaIndex.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import type { StorageLike } from "./remoteConfig";
import {
  CONTENT_META_INDEX_KEY,
  CONTENT_META_INDEX_MAX_ENTRIES,
  DESKTOP_CONTENT_META_INDEX_KEY,
  contentMetaKeyFor,
  readContentMetaIndex,
  removeContentMetaIndex,
  writeContentMetaIndex,
  type ContentMetaItem,
} from "./contentMetaIndex";

function memStorage(): StorageLike & { map: Map<string, string> } {
  const map = new Map<string, string>();
  return {
    map,
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => void map.set(k, v),
    removeItem: (k) => void map.delete(k),
  };
}

describe("contentMetaIndex", () => {
  it("selects distinct keys for remote and desktop caches", () => {
    expect(contentMetaKeyFor(false)).toBe(CONTENT_META_INDEX_KEY);
    expect(contentMetaKeyFor(true)).toBe(DESKTOP_CONTENT_META_INDEX_KEY);
  });

  it("round-trips entries sorted by savedAt desc and capped at 20", () => {
    const s = memStorage();
    const input: ContentMetaItem[] = Array.from({ length: 25 }, (_, i) => ({
      threadId: `t-${i}`,
      savedAt: 1000 + i,
      lastServerItemId: `item-${i}`,
      trimmed: i % 2 === 0,
      contentEpoch: i,
    }));
    writeContentMetaIndex(s, input);
    const out = readContentMetaIndex(s);
    expect(out).toHaveLength(CONTENT_META_INDEX_MAX_ENTRIES);
    expect(out[0].threadId).toBe("t-24");
    expect(out[out.length - 1].threadId).toBe("t-5");
    expect(out[0]).toEqual({
      threadId: "t-24",
      savedAt: 1024,
      lastServerItemId: "item-24",
      trimmed: true,
      contentEpoch: 24,
    });
  });

  it("degrades to empty array on corrupt json, wrong version, or bad items", () => {
    const s = memStorage();
    s.setItem(CONTENT_META_INDEX_KEY, "{broken");
    expect(readContentMetaIndex(s)).toEqual([]);

    s.setItem(CONTENT_META_INDEX_KEY, JSON.stringify({ version: 99, entries: [] }));
    expect(readContentMetaIndex(s)).toEqual([]);

    s.setItem(
      CONTENT_META_INDEX_KEY,
      JSON.stringify({
        version: 1,
        entries: [
          null,
          { threadId: "", savedAt: 1 },
          {
            threadId: "ok",
            savedAt: 42,
            lastServerItemId: null,
            trimmed: false,
            contentEpoch: null,
          },
        ],
      }),
    );
    expect(readContentMetaIndex(s)).toEqual([
      {
        threadId: "ok",
        savedAt: 42,
        lastServerItemId: null,
        trimmed: false,
        contentEpoch: null,
      },
    ]);
  });

  it("swallows storage errors on read, write, and remove", () => {
    const broken: StorageLike = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("quota");
      },
      removeItem: () => {
        throw new Error("denied");
      },
    };
    expect(readContentMetaIndex(broken)).toEqual([]);
    expect(() =>
      writeContentMetaIndex(broken, [
        {
          threadId: "t1",
          savedAt: 1,
          lastServerItemId: null,
          trimmed: false,
          contentEpoch: null,
        },
      ]),
    ).not.toThrow();
    expect(() => removeContentMetaIndex(broken)).not.toThrow();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/lib/contentMetaIndex.test.ts`
Expected: FAIL because `./contentMetaIndex` does not exist.

- [ ] **Step 3: Implement `desktop/src/lib/contentMetaIndex.ts`**

Create `desktop/src/lib/contentMetaIndex.ts`:

```ts
import type { ContentEntry } from "./contentStore";
import type { StorageLike } from "./remoteConfig";

export const CONTENT_META_INDEX_KEY = "yi-agent.contentMetaIndex";
export const DESKTOP_CONTENT_META_INDEX_KEY = "yi-agent.desktop.contentMetaIndex";
export const CONTENT_META_INDEX_VERSION = 1;
export const CONTENT_META_INDEX_MAX_ENTRIES = 20;

export interface ContentMetaItem {
  threadId: string;
  savedAt: number;
  lastServerItemId: string | null;
  trimmed: boolean;
  contentEpoch: number | null;
}

interface StoredMetaIndex {
  version: number;
  entries: ContentMetaItem[];
}

export function contentMetaKeyFor(desktop: boolean): string {
  return desktop ? DESKTOP_CONTENT_META_INDEX_KEY : CONTENT_META_INDEX_KEY;
}

export function toContentMetaItem(
  entry: Pick<ContentEntry, "threadId" | "savedAt" | "lastServerItemId" | "trimmed" | "contentEpoch">,
): ContentMetaItem {
  return {
    threadId: entry.threadId,
    savedAt: entry.savedAt,
    lastServerItemId: entry.lastServerItemId ?? null,
    trimmed: entry.trimmed === true,
    contentEpoch: typeof entry.contentEpoch === "number" ? entry.contentEpoch : null,
  };
}

function defaultStorage(): StorageLike | undefined {
  return globalThis.localStorage as StorageLike | undefined;
}

export function parseContentMetaIndex(raw: string | null): ContentMetaItem[] {
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (typeof parsed !== "object" || parsed === null) return [];
  const obj = parsed as Partial<StoredMetaIndex>;
  if (obj.version !== CONTENT_META_INDEX_VERSION || !Array.isArray(obj.entries)) return [];
  const out: ContentMetaItem[] = [];
  for (const item of obj.entries) {
    if (typeof item !== "object" || item === null) continue;
    const rec = item as Record<string, unknown>;
    if (typeof rec.threadId !== "string" || rec.threadId.length === 0) continue;
    if (typeof rec.savedAt !== "number" || !Number.isFinite(rec.savedAt)) continue;
    out.push({
      threadId: rec.threadId,
      savedAt: rec.savedAt,
      lastServerItemId: typeof rec.lastServerItemId === "string" ? rec.lastServerItemId : null,
      trimmed: rec.trimmed === true,
      contentEpoch:
        typeof rec.contentEpoch === "number" && Number.isFinite(rec.contentEpoch)
          ? rec.contentEpoch
          : null,
    });
  }
  return out
    .sort((a, b) => b.savedAt - a.savedAt)
    .slice(0, CONTENT_META_INDEX_MAX_ENTRIES);
}

export function readContentMetaIndex(
  storage: StorageLike | undefined = defaultStorage(),
  key: string = CONTENT_META_INDEX_KEY,
): ContentMetaItem[] {
  if (!storage) return [];
  try {
    return parseContentMetaIndex(storage.getItem(key));
  } catch {
    return [];
  }
}

export function writeContentMetaIndex(
  storage: StorageLike | undefined,
  entries: Iterable<ContentMetaItem>,
  key: string = CONTENT_META_INDEX_KEY,
): void {
  if (!storage) return;
  const normalized = [...entries]
    .sort((a, b) => b.savedAt - a.savedAt)
    .slice(0, CONTENT_META_INDEX_MAX_ENTRIES);
  const payload: StoredMetaIndex = {
    version: CONTENT_META_INDEX_VERSION,
    entries: normalized,
  };
  try {
    storage.setItem(key, JSON.stringify(payload));
  } catch {
    // Quota / private mode: losing the index only degrades to async IDB scan.
  }
}

export function removeContentMetaIndex(
  storage: StorageLike | undefined = defaultStorage(),
  key: string = CONTENT_META_INDEX_KEY,
): void {
  if (!storage) return;
  try {
    storage.removeItem(key);
  } catch {
    // Ignore storage errors.
  }
}
```

- [ ] **Step 4: Wire `CONTENT_META_INDEX_KEY` cleanup into `cacheScope.ts` + add tests**

In `desktop/src/lib/cacheScope.ts`:
- Import `CONTENT_META_INDEX_KEY` from `./contentMetaIndex`.
- In both `syncCacheScope` and `resetCacheScope`, add `storage.removeItem(CONTENT_META_INDEX_KEY);` alongside `THREAD_LIST_CACHE_KEY` and `SELECTED_THREAD_KEY`.

In `desktop/src/lib/cacheScope.test.ts`:
- Import `CONTENT_META_INDEX_KEY` from `./contentMetaIndex`.
- Assert that `syncCacheScope` and `resetCacheScope` clear `CONTENT_META_INDEX_KEY` when URL changes, and preserve it when URL matches or on desktop build.

- [ ] **Step 5: Run tests and commit**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/lib/contentMetaIndex.test.ts src/lib/cacheScope.test.ts`
Expected: PASS.

Commit:
```bash
git -C .worktrees/mobile-connect-stage1 add desktop/src/lib/contentMetaIndex.ts desktop/src/lib/contentMetaIndex.test.ts desktop/src/lib/cacheScope.ts desktop/src/lib/cacheScope.test.ts
git -C .worktrees/mobile-connect-stage1 commit -m "feat(desktop): add sync content meta index and scope cleanup"
```

---

### Task 2: Handshake Timing Telemetry (`handshakePerf.ts`)

**Files:**
- Create: `desktop/src/lib/handshakePerf.ts`
- Create: `desktop/src/lib/handshakePerf.test.ts`

**Interfaces:**
- Consumes: none (pure TypeScript).
- Produces:
  - `SelectPath = "cache_none" | "running_read" | "full_resume" | "warm" | "empty" | "unknown"`
  - `HandshakePerfSummary`
  - `HandshakePerfTracker`: `{ markInit(): void; markMeta(name: string, ms: number): void; markList(): void; markSelect(path: SelectPath): void; finish(ok: boolean): HandshakePerfSummary }`
  - `createHandshakePerf(opts: { remote: boolean; hintsCount: number; now?: () => number; report?: (summary: HandshakePerfSummary) => void }): HandshakePerfTracker`

- [ ] **Step 1: Write failing tests for `handshakePerf.ts`**

Create `desktop/src/lib/handshakePerf.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import { createHandshakePerf, type HandshakePerfSummary } from "./handshakePerf";

describe("handshakePerf", () => {
  it("computes phase timings and identifies the slowest meta call", () => {
    let t = 1000;
    const reported: HandshakePerfSummary[] = [];
    const tracker = createHandshakePerf({
      remote: true,
      hintsCount: 5,
      now: () => t,
      report: (s) => reported.push(s),
    });

    t = 1120;
    tracker.markInit();
    tracker.markMeta("build/info", 40);
    tracker.markMeta("flags/list", 55);
    t = 1300;
    tracker.markMeta("thread/listAll", 180);
    tracker.markList();
    t = 1360;
    tracker.markSelect("cache_none");
    const summary = tracker.finish(true);

    expect(reported).toEqual([summary]);
    expect(summary).toEqual({
      remote: true,
      hintsCount: 5,
      initMs: 120,
      listMs: 180,
      metaMs: 180,
      slowestMeta: { name: "thread/listAll", ms: 180 },
      selectMs: 60,
      selectPath: "cache_none",
      totalMs: 360,
      ok: true,
    });
  });

  it("handles early failure before list or select completes", () => {
    let t = 500;
    const reported: HandshakePerfSummary[] = [];
    const tracker = createHandshakePerf({
      remote: true,
      hintsCount: 0,
      now: () => t,
      report: (s) => reported.push(s),
    });

    t = 950;
    const summary = tracker.finish(false);
    expect(reported).toEqual([summary]);
    expect(summary).toEqual({
      remote: true,
      hintsCount: 0,
      initMs: 450,
      listMs: 0,
      metaMs: 0,
      slowestMeta: null,
      selectMs: null,
      selectPath: "unknown",
      totalMs: 450,
      ok: false,
    });
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/lib/handshakePerf.test.ts`
Expected: FAIL because `./handshakePerf` does not exist.

- [ ] **Step 3: Implement `desktop/src/lib/handshakePerf.ts`**

Create `desktop/src/lib/handshakePerf.ts`:

```ts
export type SelectPath =
  | "cache_none"
  | "running_read"
  | "full_resume"
  | "warm"
  | "empty"
  | "unknown";

export interface HandshakePerfSummary {
  remote: boolean;
  hintsCount: number;
  initMs: number;
  listMs: number;
  metaMs: number;
  slowestMeta: { name: string; ms: number } | null;
  selectMs: number | null;
  selectPath: SelectPath;
  totalMs: number;
  ok: boolean;
}

export interface HandshakePerfTracker {
  markInit(): void;
  markMeta(name: string, ms: number): void;
  markList(): void;
  markSelect(path: SelectPath): void;
  finish(ok: boolean): HandshakePerfSummary;
}

const defaultNow = (): number =>
  typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();

const defaultReport = (summary: HandshakePerfSummary): void => {
  console.info("[perf:handshake]", JSON.stringify(summary));
};

export function createHandshakePerf(opts: {
  remote: boolean;
  hintsCount: number;
  now?: () => number;
  report?: (summary: HandshakePerfSummary) => void;
}): HandshakePerfTracker {
  const now = opts.now ?? defaultNow;
  const report = opts.report ?? defaultReport;
  const startedAt = now();
  let initAt: number | null = null;
  let listAt: number | null = null;
  let selectAt: number | null = null;
  let selectPath: SelectPath = "unknown";
  let slowestMeta: { name: string; ms: number } | null = null;
  let maxMetaMs = 0;

  return {
    markInit() {
      initAt = now();
    },
    markMeta(name: string, ms: number) {
      const rounded = Math.max(0, Math.round(ms));
      if (rounded > maxMetaMs) maxMetaMs = rounded;
      if (slowestMeta === null || rounded > slowestMeta.ms) {
        slowestMeta = { name, ms: rounded };
      }
    },
    markList() {
      listAt = now();
    },
    markSelect(path: SelectPath) {
      selectAt = now();
      selectPath = path;
    },
    finish(ok: boolean): HandshakePerfSummary {
      const endedAt = now();
      const totalMs = Math.max(0, Math.round(endedAt - startedAt));
      const initMs = Math.max(0, Math.round((initAt ?? endedAt) - startedAt));
      const listMs =
        initAt !== null && listAt !== null
          ? Math.max(0, Math.round(listAt - initAt))
          : 0;
      const selectMs =
        listAt !== null && selectAt !== null
          ? Math.max(0, Math.round(selectAt - listAt))
          : null;
      const summary: HandshakePerfSummary = {
        remote: opts.remote,
        hintsCount: opts.hintsCount,
        initMs,
        listMs,
        metaMs: maxMetaMs,
        slowestMeta,
        selectMs,
        selectPath,
        totalMs,
        ok,
      };
      report(summary);
      return summary;
    },
  };
}
```

- [ ] **Step 4: Run test to verify it passes and commit**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/lib/handshakePerf.test.ts`
Expected: PASS.

Commit:
```bash
git -C .worktrees/mobile-connect-stage1 add desktop/src/lib/handshakePerf.ts desktop/src/lib/handshakePerf.test.ts
git -C .worktrees/mobile-connect-stage1 commit -m "feat(desktop): add handshake performance telemetry tracker"
```

---

### Task 3: Parallelize Handshake & Decouple Connected State (`useHandshakeRecovery.ts`)

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`

**Interfaces:**
- Consumes: `createHandshakePerf`, `SelectPath` from `../lib/handshakePerf`.
- Produces: updated `HandshakeRecoveryDeps` adding optional/required:
  - `setListSynced?: (v: boolean) => void` (default no-op so existing tests/callers stay clean; `App.tsx` passes `setListSynced`)
  - `selectThread: (id: string, opts?: { forceResume?: boolean }) => Promise<SelectPath | void>`
  - `onPerfSummary?: (summary: HandshakePerfSummary) => void` (optional hook for tests; defaults to `console.info`)

- [ ] **Step 1: Write failing tests in `desktop/src/hooks/useHandshakeRecovery.test.ts`**

Add tests to `desktop/src/hooks/useHandshakeRecovery.test.ts` covering:
1. `initialize` resolves → `onTraceHandshakeReady` and `setStatus("connected")` fire **before** `thread/listAll` or `ui/settings/read` resolves.
2. After `initialize` resolves, all 6 stage-2 requests (`build/info`, `flags/list`, `ui/settings/read`, `onboarding/status`, `workspace/list` via `refreshWorkspaces`, `thread/listAll`) are dispatched concurrently in the same tick without waiting for any of them to resolve.
3. `ui/settings/read` or `flags/list` or `build/info` failure does not block `thread/listAll`, `setListSynced(true)`, or `selectThread`.
4. `thread/listAll` failure calls `setListSynced(false)`, `setCurrentError`, and `scheduleReconnect`.
5. Stale client guard: if `clientRef.current` changes before stage-2 responses arrive, late responses do not mutate groups/settings/listSynced or emit perf summary.

- [ ] **Step 2: Run tests to verify new tests fail**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: FAIL on the new concurrency / early-connected assertions.

- [ ] **Step 3: Refactor `desktop/src/hooks/useHandshakeRecovery.ts`**

Implement the 3-phase handshake in `createHandshakeRecovery`:
1. Keep `epoch = onTraceHandshakeStart(client)` before the first `await`.
2. Add `isStale = () => clientRef.current !== client && registryRef.current.current() !== client` (specifically check whether `client` is still registered in `registryRef.current` or equals `clientRef.current`; when `registryRef.current` is empty as in unit tests, fall back to `clientRef.current !== client`).
3. Create `perf = createHandshakePerf({ remote: isRemoteClient(), hintsCount: Array.isArray(hints) ? hints.length : 0, report: onPerfSummary })`.
4. Phase 1 (`initialize`):
   - Send `initialize` with `resumeHints` when `isRemoteClient()`.
   - If `isStale()` return early.
   - `perf.markInit()`.
   - Apply `syncPlan` and `sideBinding` (`sideExits.flush`).
   - Immediately call `resetAttempt()`, `onTraceHandshakeReady(client, epoch)`, `setStatus("connected")`, clear connection errors across `store.ids()`, reset `prefs.repairDismissedRef.current = false`.
5. Phase 2 (concurrent metadata via `Promise.all`):
   - Measure each sub-request with a small helper `timed(name, fn)` that calls `perf.markMeta(name, elapsed)` on settle.
   - Launch all 6 in parallel:
     - `build/info` → `setBuildKind(...)` (fail-closed `"release"`, guarded by `!isStale()`)
     - `flags/list` → `setLeadAgentEnabled`, `setKanbanEnabled`, returns `leadOn` (fail-closed `false`, guarded by `!isStale()`)
     - `ui/settings/read` → apply relayUrl, theme, fontScale, watchman, island, tagNames (on error: log/ignore, do not abort `listAll`, guarded by `!isStale()`)
     - `onboarding/status` → `prefs.setOnboarding(...)` (on error: `{ needed: false, reasons: [] }`, guarded by `!isStale()`)
     - `workspace/list` → `sess.refreshWorkspaces()` (swallow error)
     - `thread/listAll` → on success (and `!isStale()`): `perf.markList()`, update `groups`/`pinned`/`store.seed`/`writeListCache`, call `setListSynced?.(true)`, fire `void connectRemoteTargets(client)` (if remote), and start `selectPromise = (async () => { ... return path; })()`.
   - If `thread/listAll` rejects: throw into outer `catch` → if `!isStale()`, `setListSynced?.(false)`, `setCurrentError`, `setStatus("error: ...")`, `scheduleReconnect()`, `perf.finish(false)`.
   - After `flags/list` and `thread/listAll` both settle (and `!isStale()`): run the existing non-awaited `leadEnsured` background补建 when `leadOn && activeSlotRef.current === LOCAL_SLOT`.
   - Wait for `selectPromise` and all stage-2 promises to settle; if `!isStale()`, call `perf.markSelect(path)` and `perf.finish(true)`.

- [ ] **Step 4: Run `useHandshakeRecovery.test.ts` and verify all pass**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/mobile-connect-stage1 add desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts
git -C .worktrees/mobile-connect-stage1 commit -m "feat(desktop): parallelize handshake and mark connected after initialize"
```

---

### Task 4: Wire Sync Meta Index, `listSynced` Guardrails, and Select Path into `App.tsx`

**Files:**
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/hooks/connectionLifecycle.ts`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `contentMetaIndex.ts` (`contentMetaKeyFor`, `readContentMetaIndex`, `writeContentMetaIndex`, `toContentMetaItem`, `ContentMetaItem`), `SelectPath` from `handshakePerf.ts`, `setListSynced` from `useHandshakeRecovery.ts`.
- Produces: complete Stage 1 end-to-end behavior in `App.tsx`.

- [ ] **Step 1: Write failing integration tests in `desktop/src/App.test.tsx`**

Add tests in `desktop/src/App.test.tsx` verifying:
1. **Sync `resumeHints` on cold start**: Pre-populate `localStorage` with `CONTENT_META_INDEX_KEY` (and keep IndexedDB / `MemoryContentStore` slow or empty on the first tick). Render `<App />` as remote client. Assert the very first `initialize` request immediately carries the `resumeHints` entries from the sync index.
2. **Early connected + `listSynced` guardrails**: Render `<App />` as remote client with cached list (`seedListCache`) and stall `thread/listAll`. Assert:
   - Status bar already shows connected (`已连接`), not `正在连接…`.
   - Cached thread badge still has `data-stale="true"`.
   - Clicking Send does **not** emit `turn/start` and keeps the draft.
   - Once `thread/listAll` resolves, `data-stale` clears.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd .worktrees/mobile-connect-stage1/desktop && npx vitest run src/App.test.tsx -t "resumeHints|data-stale|marks a cached running badge|refuses to send while offline"`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Wire `contentMetaIndex` into `App.tsx`**

In `desktop/src/App.tsx`:
1. Change `cacheMetaRef` type to `Map<string, ContentMetaItem>` (all consumers only read `threadId`, `savedAt`, `lastServerItemId`, `trimmed`, `contentEpoch`).
2. Seed `cacheMetaRef` synchronously on mount via a lazy `useRef` initializer using `readContentMetaIndex(localStorage, contentMetaKeyFor(!isRemoteClient()))` when `canCacheContent()`.
3. Add a small helper `syncMetaIndex()` that writes `cacheMetaRef.current.values()` via `writeContentMetaIndex(localStorage, ..., contentMetaKeyFor(!isRemoteClient()))`.
4. Call `syncMetaIndex()` in:
   - The mount IDB hydration `useEffect` (after reading all IDB entries into `cacheMetaRef`, to migrate/reconcile).
   - `flushContent`: on `written`, update `cacheMetaRef.current.set(id, ...)` and delete every `gone` in `outcome.evicted`, then call `syncMetaIndex()`. On `deleted`, delete `id` from `cacheMetaRef.current` and call `syncMetaIndex()`.
   - `deleteCachedContent` and `action === "drop"` in `selectThread`: after `cacheMetaRef.current.delete(id)`, call `syncMetaIndex()`.
   - `prefillFromCache`: `cacheMetaRef.current.set(entry.threadId, toContentMetaItem(entry))`.
5. Verify `persistContent` returns the written metadata (or derive `savedAt` / `trimmed` from `outcome` / `ContentMetaItem` — if `PersistOutcome` `written` variant includes `meta: ContentMetaItem`, `flushContent` has exact `savedAt`, `lastServerItemId`, `trimmed`, `contentEpoch` without recomputing `normalizeForCache`). Let's add `meta: ContentMetaItem` to the `written` variant of `PersistOutcome` in `desktop/src/lib/contentStore.ts`!

- [ ] **Step 4: Wire `listSynced` and `SelectPath` return value into `App.tsx`, `useNotificationRouter.ts`, `connectionLifecycle.ts`**

1. In `App.tsx`:
   - Add `const [listSynced, setListSynced] = useState(false);` and `const listSyncedRef = useRef(false);` (helper `updateListSynced(v: boolean)` updates both ref and state).
   - Pass `setListSynced: updateListSynced` into `createHandshakeRecovery`, `createNotificationRouter` (reset to `false` on `s.state === "exited"`), and `createConnectionLifecycle` (reset to `false` in `connectSlot` when replacing active slot).
   - Update UI guardrails in `App.tsx`:
     - `const hideUnread = isMobile && (offline || !listSynced);`
     - `statusStale={offline || !listSynced}`
     - In `send()`: if `isRemoteClient() && !listSyncedRef.current`, set `lastError = "正在同步，请稍候"`, `force`, return `false`.
   - Have `selectThread` return `Promise<SelectPath>` (`"cache_none"`, `"running_read"`, `"full_resume"`, `"warm"`, or `"unknown"`).
2. Update any existing tests in `desktop/src/App.test.tsx` whose comment/setup assumed `status !== "connected"` while `thread/listAll` is stalled (verify `marks a cached running badge as possibly stale while offline` and `refuses to send while offline and keeps the draft` still pass cleanly!).

- [ ] **Step 5: Run full desktop test suite and build**

Run:
```bash
cd .worktrees/mobile-connect-stage1/desktop && npm test && npm run build
```
Expected: All Vitest suites pass and `tsc && vite build` succeeds with 0 errors.

- [ ] **Step 6: Commit**

```bash
git -C .worktrees/mobile-connect-stage1 add desktop/src/lib/contentStore.ts desktop/src/App.tsx desktop/src/hooks/useNotificationRouter.ts desktop/src/hooks/connectionLifecycle.ts desktop/src/App.test.tsx
git -C .worktrees/mobile-connect-stage1 commit -m "feat(desktop): wire sync meta index and listSynced guardrails"
```

---

### Task 5: Full Verification & Merge Preparation

**Files:**
- Verify: all modified files in `.worktrees/mobile-connect-stage1`

- [ ] **Step 1: Run full frontend tests and TypeScript/Vite build**

Run:
```bash
cd .worktrees/mobile-connect-stage1/desktop && npm test && npm run build
```
Expected: PASS, 0 errors.

- [ ] **Step 2: Review `git diff main --stat` and check no unintended files**

Run:
```bash
git -C .worktrees/mobile-connect-stage1 status -sb && git -C .worktrees/mobile-connect-stage1 diff main --stat
```
Expected: Clean working tree, only `docs/superpowers/` and `desktop/src/` files touched.
