import { describe, expect, it, vi } from "vitest";

import {
  adoptReadFields,
  adoptReadItemPayload,
  adoptReadItems,
  adoptReadPagination,
  adoptReadPayloadIntoView,
  adoptReadTurnTimings,
} from "./adoptReadItems";
import type { Item } from "./protocol";
import { ThreadStore } from "./threadStore";

const item = (id: string): Item => ({ type: "agentMessage", id, text: id });

describe("adoptReadItems field adoption", () => {
  it("applies usage, totals, subagentTotals and turnTimings onto the view", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItems(store, "t", v, "tail", {
      items: [item("i-1")],
      usage: {
        model: "claude",
        input_tokens: 10,
        output_tokens: 5,
        cache_read_input_tokens: 2,
        cache_creation_input_tokens: 3,
        prompt_total_tokens: 12,
      },
      totals: {
        input_tokens: 100,
        output_tokens: 20,
        cache_read_input_tokens: 7,
        cache_creation_input_tokens: 8,
      },
      subagentTotals: { input_tokens: 30, output_tokens: 4, cache_read_tokens: 1 },
      turnTimings: [
        { turn_id: "u1", started_at: 1_000, completed_at: 2_000, duration_ms: 1_000 },
      ],
      hasOlder: false,
    });

    expect(v.session.items.map((i) => i.id)).toEqual(["i-1"]);
    expect(v.session.usage).toEqual({
      model: "claude",
      input: 10,
      output: 5,
      cacheRead: 2,
      cacheWrite: 3,
      promptTotal: 12,
    });
    expect(v.session.usageTotals).toEqual({
      input: 100,
      output: 20,
      cacheRead: 7,
      cacheWrite: 8,
    });
    expect(v.session.subagentTotals).toEqual({ input: 30, output: 4, cacheRead: 1 });
    expect(v.session.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 2_000,
      durationMs: 1_000,
    });
  });

  it("is a no-op when turnTimings is null or omitted", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItems(store, "t", v, "tail", {
      items: [],
      turnTimings: [
        { turn_id: "u1", started_at: 1_000, completed_at: 2_000, duration_ms: 1_000 },
      ],
    });

    adoptReadItems(store, "t", v, "tail", { items: [], turnTimings: null });
    expect(v.session.turnTimings.size).toBe(1);
    expect(v.session.turnTimings.get("u1")?.durationMs).toBe(1_000);

    // 老服务端整键省略：同样保持现有耗时不动。
    adoptReadItems(store, "t", v, "tail", { items: [] });
    expect(v.session.turnTimings.size).toBe(1);
    expect(v.session.turnTimings.get("u1")?.durationMs).toBe(1_000);
  });

  it("keeps live usage when the payload carries a stale persisted snapshot", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.session.adoptPersistedUsage({
      model: "live",
      input: 99,
      output: 9,
      cacheRead: 0,
      cacheWrite: 0,
    });
    adoptReadItems(store, "t", v, "tail", {
      items: [],
      usage: { model: "stale", input_tokens: 1, output_tokens: 1 },
    });
    expect(v.session.usage?.model).toBe("live");
  });
});

describe("adoptReadItems pagination", () => {
  it("rebuilds pagination on a tail read", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.hasOlder = true;
    v.oldestItemId = "old";
    adoptReadItems(store, "t", v, "tail", {
      items: [item("i-2"), item("i-3")],
      hasOlder: true,
      oldestItemId: "i-2",
    });
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-2");
  });

  it("leaves pagination untouched on an after read that did not degrade, but still notifies", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.hasOlder = true;
    v.oldestItemId = "i-old";
    const listener = vi.fn();
    store.subscribeThread("t", listener);

    adoptReadItems(store, "t", v, "after", { items: [item("i-new")] });

    expect(v.session.items.map((i) => i.id)).toEqual(["i-new"]);
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-old");
    // 正文已就地写进 `v`，即便分页不动也必须通知一次。
    expect(listener).toHaveBeenCalled();
  });

  it("rebuilds pagination on an after read that degraded to a tail window", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.hasOlder = false;
    v.oldestItemId = "stale";
    adoptReadItems(store, "t", v, "after", {
      items: [item("i-2")],
      hasOlder: true,
      oldestItemId: "i-2",
    });
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-2");
  });

  it("falls back to firstServerItemId when oldestItemId is omitted", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItems(store, "t", v, "tail", {
      items: [item("i-1"), item("i-2")],
      hasOlder: true,
    });
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-1");
  });

  it("degrades hasOlder to false when the server omits it", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.hasOlder = true;
    v.oldestItemId = "stale";
    adoptReadItems(store, "t", v, "tail", { items: [item("i-1")] });
    expect(v.hasOlder).toBe(false);
    expect(v.oldestItemId).toBeNull();
  });

  it("disables paging when hasOlder is true but the window is empty", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItems(store, "t", v, "tail", {
      items: [],
      hasOlder: true,
      oldestItemId: "i-1",
    });
    expect(v.hasOlder).toBe(false);
    expect(v.oldestItemId).toBeNull();
  });
});

describe("adoptReadItems granular helpers", () => {
  it("adoptReadItemPayload upserts the items", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItemPayload(v.session, { items: [item("i-1")] });
    expect(v.session.items.map((i) => i.id)).toEqual(["i-1"]);
  });

  it("adoptReadTurnTimings ignores null timings", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadTurnTimings(v.session, { items: [], turnTimings: null });
    expect(v.session.turnTimings.size).toBe(0);
  });

  it("adoptReadFields applies all four persisted pieces", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadFields(v.session, {
      items: [],
      usage: { model: "m", input_tokens: 1, output_tokens: 2 },
      totals: { input_tokens: 3, output_tokens: 4 },
      subagentTotals: { input_tokens: 5, output_tokens: 6, cache_read_tokens: 7 },
      turnTimings: [{ turn_id: "u1", started_at: 10 }],
    });
    expect(v.session.usage?.input).toBe(1);
    expect(v.session.usageTotals?.input).toBe(3);
    expect(v.session.subagentTotals).toEqual({ input: 5, output: 6, cacheRead: 7 });
    expect(v.session.turnTimings.get("u1")).toEqual({ turnId: "u1", startedAt: 10 });
  });

  it("adoptReadPagination: after mode only rebuilds on hasOlder === true", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.hasOlder = true;
    v.oldestItemId = "keep";
    expect(adoptReadPagination(v, { items: [item("i-1")] }, "after")).toBe(false);
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("keep");

    // 游标回落 `firstServerItemId()`：它来自已落进会话的条目。
    v.session.upsertItems([item("i-1")]);
    expect(
      adoptReadPagination(v, { items: [item("i-1")], hasOlder: true }, "after"),
    ).toBe(true);
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-1");
  });

  it("adoptReadPagination: none mode leaves pagination untouched", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    v.hasOlder = true;
    v.oldestItemId = "keep";
    expect(
      adoptReadPagination(
        v,
        { items: [item("i-1")], hasOlder: false, oldestItemId: "i-1" },
        "none",
      ),
    ).toBe(false);
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("keep");
  });

  it("adoptReadPayloadIntoView applies items, pagination and fields without notifying", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    const listener = vi.fn();
    store.subscribeThread("t", listener);
    adoptReadPayloadIntoView(
      v,
      {
        items: [item("i-1")],
        hasOlder: true,
        oldestItemId: "i-1",
        usage: { model: "m", input_tokens: 2, output_tokens: 3 },
      },
      { pagination: "tail" },
    );
    expect(v.session.items.map((i) => i.id)).toEqual(["i-1"]);
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-1");
    expect(v.session.usage?.input).toBe(2);
    expect(listener).not.toHaveBeenCalled();
  });

  it("adoptReadPayloadIntoView with persistedUsage false only adopts timings", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadPayloadIntoView(
      v,
      {
        items: [item("i-1")],
        hasOlder: true,
        oldestItemId: "i-1",
        usage: { model: "m", input_tokens: 2, output_tokens: 3 },
        totals: { input_tokens: 4, output_tokens: 5 },
        subagentTotals: { input_tokens: 6, output_tokens: 7, cache_read_tokens: 8 },
        turnTimings: [{ turn_id: "u1", started_at: 10 }],
      },
      { pagination: "tail", persistedUsage: false },
    );
    expect(v.session.items.map((i) => i.id)).toEqual(["i-1"]);
    expect(v.hasOlder).toBe(true);
    expect(v.oldestItemId).toBe("i-1");
    expect(v.session.usage).toBeNull();
    expect(v.session.usageTotals).toBeNull();
    expect(v.session.subagentTotals).toEqual({ input: 0, output: 0, cacheRead: 0 });
    expect(v.session.turnTimings.get("u1")).toEqual({ turnId: "u1", startedAt: 10 });
  });
});
