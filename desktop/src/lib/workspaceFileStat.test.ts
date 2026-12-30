import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RpcCall } from "./rpcCall";
import type { ThreadFsStatBatchResult } from "./generated/ThreadFsStatBatchResult";
import type { ThreadFsStatEntry } from "./generated/ThreadFsStatEntry";
import { createWorkspaceFileStatStore, workspaceFileStatKey } from "./workspaceFileStat";

const DEBOUNCE_MS = 150;
const TTL_MS = 30_000;

function entriesOf(paths: string[], kind: ThreadFsStatEntry["kind"] = "file"): ThreadFsStatBatchResult {
  return { entries: paths.map((path) => ({ path, kind })) };
}

type StatParams = {
  threadId: string;
  paths: string[];
  preferredWorktree?: string;
};

function makeCall(
  handler: (params: StatParams) => Promise<ThreadFsStatBatchResult> | ThreadFsStatBatchResult,
): { fn: ReturnType<typeof vi.fn>; call: RpcCall } {
  const fn = vi.fn(async (_method: string, params: unknown) => handler(params as StatParams));
  return { fn, call: fn as unknown as RpcCall };
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("createWorkspaceFileStatStore", () => {
  it("debounces ensureChecked calls within 150ms into a single statBatch RPC", async () => {
    const { fn, call } = makeCall((params) => entriesOf(params.paths));
    const store = createWorkspaceFileStatStore(call);

    store.ensureChecked("t1", "a.md", null);
    store.ensureChecked("t1", "b.md", null);
    store.ensureChecked("t1", "a.md", null);

    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS - 1);
    expect(fn).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1);
    expect(fn).toHaveBeenCalledTimes(1);
    const [method, params] = fn.mock.calls[0];
    expect(method).toBe("thread/fs/statBatch");
    expect(params).toEqual({ threadId: "t1", paths: ["a.md", "b.md"] });

    expect(store.getSnapshot("t1", "a.md", null)).toEqual({ path: "a.md", kind: "file" });
    expect(store.getSnapshot("t1", "b.md", null)).toEqual({ path: "b.md", kind: "file" });
    store.dispose();
  });

  it("chunks more than 64 paths into batches of 64", async () => {
    const { fn, call } = makeCall((params) => entriesOf(params.paths));
    const store = createWorkspaceFileStatStore(call);
    const paths = Array.from({ length: 65 }, (_, index) => `docs/f${index}.md`);

    for (const path of paths) store.ensureChecked("t1", path, null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);

    expect(fn).toHaveBeenCalledTimes(2);
    expect((fn.mock.calls[0][1] as StatParams).paths).toHaveLength(64);
    expect((fn.mock.calls[1][1] as StatParams).paths).toEqual(["docs/f64.md"]);
    expect(store.getSnapshot("t1", "docs/f64.md", null)?.kind).toBe("file");
    store.dispose();
  });

  it("deduplicates in-flight requests and caches hits within the 30s TTL", async () => {
    let resolveFirst!: (result: ThreadFsStatBatchResult) => void;
    let calls = 0;
    const { fn, call } = makeCall((params) => {
      calls += 1;
      if (calls === 1) {
        return new Promise<ThreadFsStatBatchResult>((resolve) => {
          resolveFirst = resolve;
        });
      }
      return entriesOf(params.paths);
    });
    const store = createWorkspaceFileStatStore(call);

    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);

    // Same path while the first request is still in flight must not enqueue another.
    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);

    resolveFirst(entriesOf(["a.md"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(store.getSnapshot("t1", "a.md", null)).toEqual({ path: "a.md", kind: "file" });

    // Fresh cache hit within TTL: no new RPC.
    await vi.advanceTimersByTimeAsync(TTL_MS - 1_000);
    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);

    // Past TTL: re-check triggers a new RPC.
    await vi.advanceTimersByTimeAsync(1_000);
    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(2);
    store.dispose();
  });

  it("passes preferredWorktree and isolates snapshots per worktree key", async () => {
    const { fn, call } = makeCall((params) => entriesOf(params.paths));
    const store = createWorkspaceFileStatStore(call);

    store.ensureChecked("t1", "docs/spec.md", ".worktrees/feat-a");
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);

    expect(fn.mock.calls[0][1]).toEqual({
      threadId: "t1",
      paths: ["docs/spec.md"],
      preferredWorktree: ".worktrees/feat-a",
    });
    expect(store.getSnapshot("t1", "docs/spec.md", ".worktrees/feat-a")).toEqual({
      path: "docs/spec.md",
      kind: "file",
    });
    expect(store.getSnapshot("t1", "docs/spec.md", null)).toBeNull();
    store.dispose();
  });

  it("invalidateMissing clears only missing entries for that thread and notifies their subscribers", async () => {
    const { call } = makeCall((params) => {
      return {
        entries: params.paths.map((path) => ({
          path,
          kind: path === "b.md" ? ("missing" as const) : ("file" as const),
        })),
      };
    });
    const store = createWorkspaceFileStatStore(call);
    const aListener = vi.fn();
    const bListener = vi.fn();
    const otherThreadListener = vi.fn();
    store.subscribe(workspaceFileStatKey("t1", "a.md", null), aListener);
    store.subscribe(workspaceFileStatKey("t1", "b.md", null), bListener);
    store.subscribe(workspaceFileStatKey("t2", "b.md", null), otherThreadListener);

    store.ensureChecked("t1", "a.md", null);
    store.ensureChecked("t1", "b.md", null);
    store.ensureChecked("t2", "b.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    aListener.mockClear();
    bListener.mockClear();
    otherThreadListener.mockClear();

    store.invalidateMissing("t1");

    expect(store.getSnapshot("t1", "a.md", null)).toEqual({ path: "a.md", kind: "file" });
    expect(store.getSnapshot("t1", "b.md", null)).toBeNull();
    expect(store.getSnapshot("t2", "b.md", null)).toEqual({ path: "b.md", kind: "missing" });
    expect(aListener).not.toHaveBeenCalled();
    expect(bListener).toHaveBeenCalledTimes(1);
    expect(otherThreadListener).not.toHaveBeenCalled();
    store.dispose();
  });

  it("markMissing demotes every worktree variant of the path and notifies subscribers", async () => {
    const { call } = makeCall((params) => entriesOf(params.paths));
    const store = createWorkspaceFileStatStore(call);
    const rootListener = vi.fn();
    const wtListener = vi.fn();
    const otherListener = vi.fn();
    store.subscribe(workspaceFileStatKey("t1", "a.md", null), rootListener);
    store.subscribe(workspaceFileStatKey("t1", "a.md", ".worktrees/feat-a"), wtListener);
    store.subscribe(workspaceFileStatKey("t1", "other.md", null), otherListener);

    store.ensureChecked("t1", "a.md", null);
    store.ensureChecked("t1", "a.md", ".worktrees/feat-a");
    store.ensureChecked("t1", "other.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    rootListener.mockClear();
    wtListener.mockClear();
    otherListener.mockClear();

    store.markMissing("t1", "a.md");

    expect(store.getSnapshot("t1", "a.md", null)?.kind).toBe("missing");
    expect(store.getSnapshot("t1", "a.md", ".worktrees/feat-a")?.kind).toBe("missing");
    expect(store.getSnapshot("t1", "other.md", null)?.kind).toBe("file");
    expect(rootListener).toHaveBeenCalledTimes(1);
    expect(wtListener).toHaveBeenCalledTimes(1);
    expect(otherListener).not.toHaveBeenCalled();
    store.dispose();
  });

  it("disables future RPCs silently on JSON-RPC -32601 method not found", async () => {
    const fn = vi.fn(async () => {
      throw { code: -32601, message: "method not found" };
    });
    const store = createWorkspaceFileStatStore(fn as unknown as RpcCall);

    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(store.getSnapshot("t1", "a.md", null)).toBeNull();

    store.ensureChecked("t1", "b.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(store.getSnapshot("t1", "b.md", null)).toBeNull();
    store.dispose();
  });

  it("drops transient failures without throwing and allows later retries", async () => {
    let shouldFail = true;
    const { fn, call } = makeCall((params) => {
      if (shouldFail) throw new Error("connection lost");
      return entriesOf(params.paths);
    });
    const store = createWorkspaceFileStatStore(call);
    const listener = vi.fn();
    store.subscribe(workspaceFileStatKey("t1", "a.md", null), listener);

    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(listener).not.toHaveBeenCalled();
    expect(store.getSnapshot("t1", "a.md", null)).toBeNull();

    shouldFail = false;
    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(2);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.getSnapshot("t1", "a.md", null)?.kind).toBe("file");
    store.dispose();
  });

  it("stops timers, writes, and notifications after dispose", async () => {
    let resolveFirst!: (result: ThreadFsStatBatchResult) => void;
    const { fn, call } = makeCall(() => {
      return new Promise<ThreadFsStatBatchResult>((resolve) => {
        resolveFirst = resolve;
      });
    });
    const store = createWorkspaceFileStatStore(call);
    const listener = vi.fn();
    store.subscribe(workspaceFileStatKey("t1", "a.md", null), listener);

    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);

    store.dispose();
    resolveFirst(entriesOf(["a.md"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(listener).not.toHaveBeenCalled();
    expect(store.getSnapshot("t1", "a.md", null)).toBeNull();

    store.ensureChecked("t1", "b.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("unsubscribes listeners", async () => {
    const { call } = makeCall((params) => entriesOf(params.paths));
    const store = createWorkspaceFileStatStore(call);
    const listener = vi.fn();
    const unsubscribe = store.subscribe(workspaceFileStatKey("t1", "a.md", null), listener);
    unsubscribe();

    store.ensureChecked("t1", "a.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(listener).not.toHaveBeenCalled();
    store.dispose();
  });

  it("markMissing matches cached resolvedPath so remapped-link demotion works", async () => {
    const resolved = {
      entries: [
        {
          path: "docs/spec.md",
          kind: "file" as const,
          resolvedPath: ".worktrees/feat-a/docs/spec.md",
        },
        { path: "other.md", kind: "file" as const },
      ],
    };
    const { call } = makeCall(() => resolved);
    const store = createWorkspaceFileStatStore(call);
    const remappedListener = vi.fn();
    store.subscribe(workspaceFileStatKey("t1", "docs/spec.md", ".worktrees/feat-a"), remappedListener);

    store.ensureChecked("t1", "docs/spec.md", ".worktrees/feat-a");
    store.ensureChecked("t1", "other.md", null);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(store.getSnapshot("t1", "docs/spec.md", ".worktrees/feat-a")).toEqual({
      path: "docs/spec.md",
      kind: "file",
      resolvedPath: ".worktrees/feat-a/docs/spec.md",
    });
    remappedListener.mockClear();

    // The file tab reports the resolved path it opened, not the parsed relPath.
    store.markMissing("t1", ".worktrees/feat-a/docs/spec.md");

    expect(store.getSnapshot("t1", "docs/spec.md", ".worktrees/feat-a")).toEqual({
      path: "docs/spec.md",
      kind: "missing",
    });
    expect(store.getSnapshot("t1", "other.md", null)?.kind).toBe("file");
    expect(remappedListener).toHaveBeenCalledTimes(1);
    store.dispose();
  });
});
