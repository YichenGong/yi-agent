import { describe, expect, it } from "vitest";

import type { ThreadSummary } from "./protocol";
import { Session } from "./session";
import { parseSyncPlan } from "./syncPlan";
import { ThreadStore } from "./threadStore";
import {
  createSelectionAttemptGuard,
  resolveCachedPagination,
  resolveRemoteSyncPlan,
  shouldReusePrefetchedTail,
  shouldSkipPreResumeSubagentRefresh,
  type RemoteSyncPlanInput,
} from "./threadSelectionHelpers";

const summary = (over: Partial<ThreadSummary> = {}): ThreadSummary => ({
  thread_id: "t1",
  cwd: "/w",
  model: "m",
  created_at: 0,
  updated_at: 0,
  title: null,
  ...over,
});

const cached = (over: Partial<{
  contentEpoch: number | null;
  lastServerItemId: string | null;
  trimmed: boolean;
}> = {}) => ({
  contentEpoch: 3,
  lastServerItemId: "i-3",
  trimmed: false,
  ...over,
});

const input = (over: Partial<RemoteSyncPlanInput> = {}): RemoteSyncPlanInput => ({
  remote: true,
  threadId: "t1",
  plan: new Map(),
  summary: summary(),
  cached: cached(),
  sessionContentEpoch: null,
  wasEvicted: false,
  hasView: true,
  running: false,
  inWindow: false,
  warm: false,
  inFlightResume: false,
  forceResume: false,
  hasClient: true,
  toppedUp: false,
  ...over,
});

describe("resolveRemoteSyncPlan", () => {
  it("branch drop: server plan says the thread is gone", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "drop", epoch: 4 }] });
    const out = resolveRemoteSyncPlan(input({ plan }));
    expect(out.decision).toBe("drop");
    expect(out.reconcile).toBe("drop");
    expect(out.selectPath).toBeNull();
  });

  it("branch none: valid cache inside the subscription window", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, inWindow: true }));
    expect(out.decision).toBe("none");
    expect(out.reconcile).toBe("none");
    expect(out.epoch).toBe(3);
    expect(out.cachedLastServerItemId).toBe("i-3");
    expect(out.trimmed).toBe(false);
    expect(out.noneNeedsCatchUp).toBe(true);
    expect(out.silentTopUp).toBe(true);
    // 缓存命中 + 窗口内 → 早退为 cache_none（不冷读尾部）。
    expect(out.selectPath).toBe("cache_none");
    expect(out.adoptPrefetch).toBe(true);
  });

  it("seeds the cache epoch onto an unknown session contentEpoch", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, inWindow: true }));
    expect(out.seedEpoch).toBe(3);
    const known = resolveRemoteSyncPlan(
      input({ plan, inWindow: true, sessionContentEpoch: 1 }),
    );
    expect(known.seedEpoch).toBeNull();
  });

  it("branch none: running valid cache yields running_read and catchingUp", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 2 }] });
    const out = resolveRemoteSyncPlan(input({ plan, running: true }));
    expect(out.decision).toBe("none");
    expect(out.selectPath).toBe("running_read");
    expect(out.catchingUp).toBe(true);
    expect(out.silentTopUp).toBe(false);
  });

  it("branch none: forceResume on a valid cache re-reads the tail", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, forceResume: true, warm: true }));
    expect(out.decision).toBe("none");
    expect(out.reconcile).toBe("none");
    expect(out.selectPath).toBe("readonly_tail");
    expect(out.noneNeedsCatchUp).toBe(true);
    expect(out.silentTopUp).toBe(false);
  });

  it("branch none: forceResume without a client still falls through to unknown", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, forceResume: true, hasClient: false }));
    expect(out.decision).toBe("none");
    expect(out.reconcile).toBe("none");
    expect(out.selectPath).toBe("unknown");
  });

  it("branch none: a valid cold cache ends as cache_none, not readonly_tail", () => {
    // 回归：hook 在 `none` 对账里 `warm.current.add(id)`（useThreadSelection.ts 的
    // `action === "none"` 分支），故远端只读尾部守卫为假、热会话早退先返回。
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(
      input({ plan, inWindow: false, running: false, warm: false, hasClient: true }),
    );
    expect(out.decision).toBe("none");
    expect(out.reconcile).toBe("none");
    expect(out.noneNeedsCatchUp).toBe(true);
    expect(out.selectPath).toBe("cache_none");
  });

  it("branch none: a valid cold cache without a client is cache_none, not unknown", () => {
    // 回归：`none` 已把 id 记进 warm，所以即使没有 client 也先命中热会话早退。
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(
      input({ plan, inWindow: false, running: false, warm: false, hasClient: false }),
    );
    expect(out.decision).toBe("none");
    expect(out.reconcile).toBe("none");
    expect(out.selectPath).toBe("cache_none");
  });

  it("branch full: desktop cold open falls through to full resume", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "full", epoch: 5 }] });
    const out = resolveRemoteSyncPlan(input({ remote: false, plan, hasView: false }));
    expect(out.decision).toBe("full");
    expect(out.reconcile).toBe("skip");
    expect(out.selectPath).toBe("full_resume");
  });

  it("branch full: desktop forceResume bypasses the warm early return", () => {
    const out = resolveRemoteSyncPlan(
      input({ remote: false, hasView: false, warm: true, forceResume: true }),
    );
    expect(out.decision).toBe("full");
    expect(out.selectPath).toBe("full_resume");
  });

  it("branch warm: remote thread already inside the subscription window", () => {
    const out = resolveRemoteSyncPlan(input({ inWindow: true }));
    expect(out.decision).toBe("warm");
    expect(out.selectPath).toBe("warm");
    expect(out.reconcile).toBe("full");
  });

  it("branch warm: remote thread flagged warm is a view-only swap", () => {
    const out = resolveRemoteSyncPlan(input({ warm: true }));
    expect(out.decision).toBe("warm");
    expect(out.selectPath).toBe("warm");
    expect(out.adoptPrefetch).toBe(false);
  });

  it("branch warm: desktop already-warm thread early-returns warm", () => {
    const out = resolveRemoteSyncPlan(
      input({ remote: false, hasView: false, warm: true }),
    );
    expect(out.decision).toBe("warm");
    expect(out.selectPath).toBe("warm");
  });

  it("branch warm: desktop in-flight resume early-returns warm", () => {
    const out = resolveRemoteSyncPlan(
      input({ remote: false, hasView: false, inFlightResume: true }),
    );
    expect(out.decision).toBe("warm");
    expect(out.selectPath).toBe("warm");
  });

  it("branch warm: desktop running thread reads a snapshot and returns running_read", () => {
    const out = resolveRemoteSyncPlan(
      input({ remote: false, hasView: true, running: true }),
    );
    expect(out.decision).toBe("warm");
    expect(out.selectPath).toBe("running_read");
    expect(out.snapshotRead).toBe(true);
  });

  it("branch warm: desktop running thread with an in-flight resume skips the snapshot", () => {
    const out = resolveRemoteSyncPlan(
      input({ remote: false, hasView: true, running: true, inFlightResume: true }),
    );
    expect(out.decision).toBe("warm");
    expect(out.selectPath).toBe("running_read");
    expect(out.snapshotRead).toBe(false);
  });

  it("branch readonly_tail: remote cold open with a stale cache and a client", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "full", epoch: 5 }] });
    const out = resolveRemoteSyncPlan(input({ plan }));
    expect(out.decision).toBe("readonly_tail");
    expect(out.reconcile).toBe("full");
    expect(out.selectPath).toBe("readonly_tail");
    expect(out.epoch).toBe(5);
    expect(out.noneNeedsCatchUp).toBe(false);
  });

  it("branch readonly_tail: evicted-but-empty cache forces full reconcile", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, wasEvicted: true }));
    expect(out.decision).toBe("readonly_tail");
    expect(out.reconcile).toBe("full");
    expect(out.noneNeedsCatchUp).toBe(false);
  });

  it("branch full: a remote stale cache without a client reports unknown", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "full", epoch: 5 }] });
    const out = resolveRemoteSyncPlan(input({ plan, hasClient: false }));
    expect(out.decision).toBe("full");
    expect(out.reconcile).toBe("full");
    expect(out.selectPath).toBe("unknown");
  });

  it("falls back to the summary epoch when the plan does not cover the thread", () => {
    const same = resolveRemoteSyncPlan(
      input({
        summary: summary({ content_epoch: 3 }),
        cached: cached({ contentEpoch: 3 }),
        inWindow: true,
      }),
    );
    expect(same.reconcile).toBe("none");

    const stale = resolveRemoteSyncPlan(
      input({ summary: summary({ content_epoch: 4 }), cached: cached({ contentEpoch: 3 }) }),
    );
    expect(stale.reconcile).toBe("full");
    expect(stale.epoch).toBe(4);
  });

  it("skips cache reconciliation when the store has no view", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "drop", epoch: 1 }] });
    const out = resolveRemoteSyncPlan(input({ plan, hasView: false }));
    expect(out.reconcile).toBe("skip");
    expect(out.seedEpoch).toBeNull();
    expect(out.decision).toBe("readonly_tail");
  });

  it("suppresses silent top-up after it already ran on this connection", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, inWindow: true, toppedUp: true }));
    expect(out.silentTopUp).toBe(false);
  });

  it("suppresses silent top-up for forceResume", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    const out = resolveRemoteSyncPlan(input({ plan, inWindow: true, forceResume: true }));
    expect(out.silentTopUp).toBe(false);
  });

  it("projects whether a trimmed cache should expose the head paging cursor", () => {
    const plan = parseSyncPlan({ syncPlan: [{ threadId: "t1", action: "none", epoch: 3 }] });
    expect(
      resolveRemoteSyncPlan(input({ plan, inWindow: true, cached: cached({ trimmed: true }) })).trimmed,
    ).toBe(true);
    expect(
      resolveRemoteSyncPlan(input({ plan, inWindow: true, cached: cached({ trimmed: false }) })).trimmed,
    ).toBe(false);
  });
});

describe("shouldSkipPreResumeSubagentRefresh", () => {
  it("skips the doomed pre-resume refresh for a cold desktop thread", () => {
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: false,
        warm: false,
        inFlightResume: false,
        status: "idle",
      }),
    ).toBe(true);
  });

  it("refreshes immediately for a warm desktop thread", () => {
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: false,
        warm: true,
        inFlightResume: false,
        status: "idle",
      }),
    ).toBe(false);
  });

  it("refreshes immediately while a resume is in flight", () => {
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: false,
        warm: false,
        inFlightResume: true,
        status: "idle",
      }),
    ).toBe(false);
  });

  it("refreshes immediately for a running or awaiting-approval desktop thread", () => {
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: false,
        warm: false,
        inFlightResume: false,
        status: "running",
      }),
    ).toBe(false);
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: false,
        warm: false,
        inFlightResume: false,
        status: "awaiting_approval",
      }),
    ).toBe(false);
  });

  it("never skips for remote clients", () => {
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: true,
        warm: false,
        inFlightResume: false,
        status: "idle",
      }),
    ).toBe(false);
  });

  it("treats a missing status as idle", () => {
    expect(
      shouldSkipPreResumeSubagentRefresh({
        remote: false,
        warm: false,
        inFlightResume: false,
      }),
    ).toBe(true);
  });
});

describe("resolveCachedPagination", () => {
  it("projects a trimmed cache onto an open-ended head page", () => {
    expect(resolveCachedPagination({ trimmed: true, firstServerItemId: "i-10" })).toEqual({
      hasOlder: true,
      oldestItemId: "i-10",
    });
  });

  it("leaves pagination untouched for an untrimmed cache", () => {
    expect(resolveCachedPagination({ trimmed: false, firstServerItemId: "i-10" })).toBeNull();
  });

  it("keeps a null cursor when the session has no server item yet", () => {
    expect(resolveCachedPagination({ trimmed: true, firstServerItemId: null })).toEqual({
      hasOlder: true,
      oldestItemId: null,
    });
  });
});

describe("shouldReusePrefetchedTail", () => {
  it("reuses a prefetch that targets the selected thread", () => {
    expect(shouldReusePrefetchedTail({ threadId: "t1" }, "t1")).toBe(true);
  });

  it("ignores a prefetch for another thread", () => {
    expect(shouldReusePrefetchedTail({ threadId: "t2" }, "t1")).toBe(false);
  });

  it("is false without a prefetch", () => {
    expect(shouldReusePrefetchedTail(undefined, "t1")).toBe(false);
    expect(shouldReusePrefetchedTail(null, "t1")).toBe(false);
  });
});

describe("createSelectionAttemptGuard", () => {
  it("stays current while every bound snapshot still matches", () => {
    const store = new ThreadStore();
    const v = store.view("t1");
    const clientRef = { current: { id: "c1" } };
    const pending = { current: new Map([["t1", { token: "tok" }]]) };
    const guard = createSelectionAttemptGuard({
      threadId: "t1",
      client: { ref: clientRef, expected: clientRef.current },
      view: { store, expected: v },
      session: { store, expected: v.session },
      slot: { ref: { current: "local" }, expected: "local" },
      token: { read: () => pending.current.get("t1")?.token, expected: "tok" },
    });
    expect(guard()).toBe(true);
  });

  it("expires when the client changed", () => {
    const clientRef = { current: { id: "c1" } };
    const guard = createSelectionAttemptGuard({
      threadId: "t1",
      client: { ref: clientRef, expected: clientRef.current },
    });
    expect(guard()).toBe(true);
    clientRef.current = { id: "c2" };
    expect(guard()).toBe(false);
  });

  it("expires when the store view was replaced", () => {
    const store = new ThreadStore();
    const v = store.view("t1");
    const guard = createSelectionAttemptGuard({ threadId: "t1", view: { store, expected: v } });
    expect(guard()).toBe(true);
    store.drop("t1");
    expect(guard()).toBe(false);
  });

  it("expires when the session instance changed", () => {
    const store = new ThreadStore();
    const expected = new Session();
    const guard = createSelectionAttemptGuard({ threadId: "t1", session: { store, expected } });
    expect(guard()).toBe(false);
    store.view("t1").session = expected;
    expect(guard()).toBe(true);
    store.view("t1").session = new Session();
    expect(guard()).toBe(false);
  });

  it("expires when the active slot changed", () => {
    const slotRef = { current: "local" };
    const guard = createSelectionAttemptGuard({
      threadId: "t1",
      slot: { ref: slotRef, expected: "local" },
    });
    expect(guard()).toBe(true);
    slotRef.current = "work-ssh";
    expect(guard()).toBe(false);
  });

  it("expires when the pending-resume token changed or vanished", () => {
    const pending = { current: new Map([["t1", { token: "tok" }]]) };
    const guard = createSelectionAttemptGuard({
      threadId: "t1",
      token: { read: () => pending.current.get("t1")?.token, expected: "tok" },
    });
    expect(guard()).toBe(true);
    pending.current.set("t1", { token: "other" });
    expect(guard()).toBe(false);
    pending.current.delete("t1");
    expect(guard()).toBe(false);
  });

  it("honours settled, extra predicates and explicit expiry", () => {
    const extra = { ok: true };
    let settled = false;
    const guard = createSelectionAttemptGuard({
      threadId: "t1",
      extra: () => extra.ok,
      isSettled: () => settled,
    });
    expect(guard()).toBe(true);
    extra.ok = false;
    expect(guard()).toBe(false);
    extra.ok = true;
    settled = true;
    expect(guard()).toBe(false);
    settled = false;
    guard.expire();
    expect(guard()).toBe(false);
  });

  it("ignores unbound dimensions", () => {
    expect(createSelectionAttemptGuard({ threadId: "t1" })()).toBe(true);
  });

  it("expires when a session guard finds no view at all", () => {
    const store = new ThreadStore();
    const guard = createSelectionAttemptGuard({
      threadId: "t1",
      session: { store, expected: new Session() },
    });
    expect(guard()).toBe(false);
  });
});
