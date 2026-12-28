/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { SubagentRailStore } from "../lib/subagents";
import { ThreadStore } from "../lib/threadStore";
import {
  useSubagentRailVersion,
  useThreadDraftVersion,
  useThreadHasContent,
  useThreadStoreSummaryVersion,
  useThreadStoreVersion,
  useThreadVersion,
} from "./useThreadStore";

describe("useThreadStoreVersion", () => {
  it("re-renders on any thread write and exposes the new version", () => {
    const store = new ThreadStore();
    const { result } = renderHook(() => useThreadStoreVersion(store));

    const before = result.current;
    act(() => {
      store.setDraft("t1", "hello");
    });
    expect(result.current).toBe(before + 1);

    act(() => {
      store.setDraft("t2", "other");
    });
    expect(result.current).toBe(before + 2);
  });
});

describe("useThreadVersion", () => {
  it("re-renders only for the subscribed thread's content changes", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadVersion(store, "t1");
    });
    expect(renders).toBe(1);
    const before = result.current;

    act(() => {
      store.applyNotification({
        method: "item/delta",
        params: { thread_id: "t2", item_id: "a2", delta: "other" },
      });
    });
    expect(renders).toBe(1);

    act(() => {
      store.applyNotification({
        method: "item/delta",
        params: { thread_id: "t1", item_id: "a1", delta: "hello" },
      });
    });
    expect(renders).toBe(2);
    expect(result.current).toBe(before + 1);
  });

  it("does not re-render on the subscribed thread's draft writes", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadVersion(store, "t1");
    });
    const before = result.current;

    act(() => {
      store.setDraft("t1", "typing");
    });
    expect(renders).toBe(1);
    expect(result.current).toBe(before);
  });

  it("returns 0 and does not subscribe when the thread id is null", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadVersion(store, null);
    });

    expect(result.current).toBe(0);
    expect(renders).toBe(1);

    act(() => {
      store.applyNotification({
        method: "item/delta",
        params: { thread_id: "t1", item_id: "a1", delta: "hello" },
      });
    });
    expect(renders).toBe(1);
    expect(result.current).toBe(0);
  });
});

describe("useThreadHasContent", () => {
  it("flips from false to true on the first content item and stays true across more deltas", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadHasContent(store, "t1");
    });
    expect(result.current).toBe(false);
    const before = renders;

    // Drafts and status writes do not change the boolean, so no re-render.
    act(() => {
      store.setDraft("t1", "typing");
      store.setStatus("t1", "running");
    });
    expect(result.current).toBe(false);
    expect(renders).toBe(before);

    act(() => {
      store.applyNotification({
        method: "item/started",
        params: { thread_id: "t1", item: { type: "userMessage", id: "u1", text: "hi" } },
      });
    });
    expect(result.current).toBe(true);
    const flipped = renders;

    act(() => {
      store.applyNotification({
        method: "item/delta",
        params: { thread_id: "t1", item_id: "a1", delta: "more" },
      });
    });
    expect(result.current).toBe(true);
    expect(renders).toBe(flipped);
  });

  it("returns false and does not subscribe when the thread id is null", () => {
    const store = new ThreadStore();
    const { result } = renderHook(() => useThreadHasContent(store, null));
    expect(result.current).toBe(false);
  });
});

describe("useThreadStoreSummaryVersion", () => {
  it("re-renders on summary changes but not on deltas or drafts", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadStoreSummaryVersion(store);
    });
    expect(renders).toBe(1);
    const before = result.current;

    act(() => {
      store.applyNotification({
        method: "item/delta",
        params: { thread_id: "t1", item_id: "a1", delta: "hello" },
      });
      store.setDraft("t1", "typing");
    });
    expect(renders).toBe(1);
    expect(result.current).toBe(before);

    act(() => {
      store.setStatus("t1", "running");
    });
    expect(renders).toBe(2);
    expect(result.current).toBe(before + 1);
  });
});

describe("useThreadDraftVersion", () => {
  it("re-renders only when the subscribed thread's draft changes", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadDraftVersion(store, "t1");
    });
    const before = result.current;

    act(() => {
      store.setDraft("t2", "other");
    });
    expect(renders).toBe(1);

    act(() => {
      store.applyNotification({
        method: "item/delta",
        params: { thread_id: "t1", item_id: "a1", delta: "content" },
      });
    });
    expect(renders).toBe(1);

    act(() => {
      store.setDraft("t1", "hello");
    });
    expect(renders).toBe(2);
    expect(result.current).toBe(before + 1);
  });

  it("returns 0 and does not subscribe when the thread id is null", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadDraftVersion(store, null);
    });
    expect(result.current).toBe(0);
    expect(renders).toBe(1);

    act(() => {
      store.setDraft("t1", "hello");
    });
    expect(renders).toBe(1);
    expect(result.current).toBe(0);
  });
});

describe("useSubagentRailVersion", () => {
  it("re-renders only for the subscribed thread's rail", () => {
    const railStore = new SubagentRailStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useSubagentRailVersion(railStore, "t1");
    });
    const before = result.current;

    act(() => {
      railStore.set("t2", []);
    });
    expect(renders).toBe(1);

    act(() => {
      railStore.set("t1", []);
    });
    expect(renders).toBe(2);
    expect(result.current).toBe(before + 1);
  });

  it("returns 0 when the thread id is null", () => {
    const railStore = new SubagentRailStore();
    const { result } = renderHook(() => useSubagentRailVersion(railStore, null));
    expect(result.current).toBe(0);
  });
});
