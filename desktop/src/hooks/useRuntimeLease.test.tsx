/** @vitest-environment jsdom */
import { describe, expect, it, vi, beforeEach } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { useRuntimeLease, type LeaseDeps } from "./useRuntimeLease";

/**
 * Every shell call is recorded. The whole point of this file is that the list
 * stays empty: the embedded runtime has no guardian lease to acquire, so the
 * desktop must not ask the Tauri shell for one.
 */
const calls: Array<{ cmd: string; args: unknown }> = [];

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string, args: unknown) => {
    calls.push({ cmd, args });
    return undefined;
  },
}));

function deps(over: Partial<LeaseDeps> = {}): LeaseDeps {
  return {
    activeProject: "/p/a",
    threads: [],
    revision: "a",
    ...over,
  };
}

const flush = async () => {
  await act(async () => {
    for (let i = 0; i < 50; i += 1) await Promise.resolve();
  });
};

describe("useRuntimeLease: embedded-only contract", () => {
  beforeEach(() => {
    calls.length = 0;
  });

  it("asks the shell for nothing on mount, even with an open and a busy project", async () => {
    renderHook(() =>
      useRuntimeLease(
        deps({
          activeProject: "/p/a",
          threads: [
            { cwd: "/p/a", status: "running" },
            { cwd: "/p/b", status: "idle" },
          ],
          revision: "a|b",
        }),
      ),
    );
    await flush();
    expect(calls).toEqual([]);
  });

  it("asks the shell for nothing when the project or the revision changes", async () => {
    const { rerender } = renderHook((props: LeaseDeps) => useRuntimeLease(props), {
      initialProps: deps(),
    });
    await flush();

    rerender(
      deps({
        activeProject: "/p/b",
        threads: [{ cwd: "/p/a", status: "running" }],
        revision: "b|a",
      }),
    );
    await flush();

    rerender(deps({ activeProject: null, revision: "none" }));
    await flush();

    expect(calls).toEqual([]);
  });

  it("reports no preparation issues", async () => {
    const { result } = renderHook(() => useRuntimeLease(deps()));
    await flush();

    expect(result.current.issues.size).toBe(0);
    expect(result.current.issues.has("/p/a")).toBe(false);
    expect(result.current.issues.get("/p/a")).toBeUndefined();
  });

  it("prepares nothing on demand and says so with null", async () => {
    // The create-conversation and cold-resume paths used to gate on a
    // `managedReady` answer before `thread/start`. `null` is the contract for
    // "there is nothing to prepare, proceed".
    const { result } = renderHook(() =>
      useRuntimeLease(deps({ activeProject: null, revision: "none" })),
    );
    await flush();

    let view: unknown = "not asked";
    await act(async () => {
      view = await result.current.prepareProject("/p/a");
    });

    expect(view).toBeNull();
    expect(calls).toEqual([]);
  });

  it("retries silently: no shell call, no throw, no issue", async () => {
    const { result } = renderHook(() =>
      useRuntimeLease(deps({ activeProject: null, revision: "none" })),
    );
    await flush();

    act(() => {
      expect(() => result.current.retryProject("/p/a")).not.toThrow();
    });
    await flush();

    expect(calls).toEqual([]);
    expect(result.current.issues.size).toBe(0);
  });

  it("returns the same feedback object across renders", async () => {
    // Nothing in the answer depends on the props, so it is a module constant
    // rather than per-render state: an unstable object would re-render every
    // consumer on every selection change for no reason.
    const first = renderHook(() => useRuntimeLease(deps())).result.current;
    const second = renderHook(() => useRuntimeLease(deps({ activeProject: "/p/z" })))
      .result.current;
    expect(second).toBe(first);
  });
});
