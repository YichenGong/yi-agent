/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { SubagentRailStore } from "../lib/subagents";
import { ThreadStore } from "../lib/threadStore";
import {
  useSubagentRailVersion,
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
  it("re-renders only for the subscribed thread", () => {
    const store = new ThreadStore();
    let renders = 0;
    const { result } = renderHook(() => {
      renders += 1;
      return useThreadVersion(store, "t1");
    });
    expect(renders).toBe(1);
    const before = result.current;

    act(() => {
      store.setDraft("t2", "other");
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
      return useThreadVersion(store, null);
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
