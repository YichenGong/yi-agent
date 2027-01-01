/** @vitest-environment jsdom */
import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  normalizeInstallProgress,
  useRemoteEnvironments,
} from "./useRemoteEnvironments";

const mocks = vi.hoisted(() => {
  const listeners = new Map<string, (e: { payload?: unknown }) => void>();
  const state = {
    enabled: true,
    servers: [] as Array<{
      id: string;
      label: string;
      host: string;
      workspaces?: string[];
    }>,
    slots: {} as Record<
      string,
      {
        status: string;
        stage?: string;
        lastError?: string;
        errorCode?: string;
        runningVersion?: string | null;
        progress?: {
          transferredBytes: number;
          totalBytes?: number;
          bytesPerSec?: number;
          resumed?: boolean;
          mode?: string;
        } | null;
      }
    >,
    failAdd: false,
    failRemove: false,
  };
  const cloneServers = () =>
    state.servers.map((s) => ({ ...s, workspaces: [...(s.workspaces ?? [])] }));
  const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "remote_enabled":
        return state.enabled;
      case "remote_list":
        return { enabled: true, servers: cloneServers() };
      case "remote_status":
        return { slots: state.slots };
      case "remote_workspace_add": {
        if (state.failAdd) throw new Error("add boom");
        const server = state.servers.find((s) => s.id === args?.serverId);
        const path = String(args?.path ?? "");
        if (server) {
          server.workspaces = [...(server.workspaces ?? []), path];
        }
        return { enabled: true, servers: cloneServers() };
      }
      case "remote_workspace_remove": {
        if (state.failRemove) throw new Error("remove boom");
        const server = state.servers.find((s) => s.id === args?.serverId);
        const path = String(args?.path ?? "");
        if (server) {
          server.workspaces = (server.workspaces ?? []).filter((p) => p !== path);
        }
        return { enabled: true, servers: cloneServers() };
      }
      default:
        throw new Error(`unexpected invoke: ${cmd}`);
    }
  });
  const listen = vi.fn(
    async (event: string, handler: (e: { payload?: unknown }) => void) => {
      listeners.set(event, handler);
      return () => listeners.delete(event);
    },
  );
  return { state, invoke, listen, listeners };
});

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: mocks.listen }));

beforeEach(() => {
  mocks.state.enabled = true;
  mocks.state.servers = [
    { id: "gpu", label: "GPU 机", host: "dev@gpu", workspaces: ["/a"] },
  ];
  mocks.state.slots = { gpu: { status: "connected" } };
  mocks.state.failAdd = false;
  mocks.state.failRemove = false;
  mocks.listeners.clear();
  mocks.invoke.mockClear();
  mocks.listen.mockClear();
});

describe("useRemoteEnvironments statuses", () => {
  it("keeps trimmed detail on install progress and ignores empty or non-string detail", () => {
    expect(
      normalizeInstallProgress({
        transferredBytes: 0,
        mode: "zigbuild",
        detail: "  yi-agent-app-server (18, 12s)  ",
      } as never),
    ).toEqual({
      transferredBytes: 0,
      mode: "zigbuild",
      detail: "yi-agent-app-server (18, 12s)",
    });

    // 空白 detail 不进入归一化结果：前端用「有没有这个键」判断要不要展示。
    const blank = normalizeInstallProgress({
      transferredBytes: 0,
      detail: "   ",
    } as never);
    expect(blank).toEqual({ transferredBytes: 0 });
    expect(blank && "detail" in blank).toBe(false);

    const nonString = normalizeInstallProgress({
      transferredBytes: 0,
      detail: 42,
    } as never);
    expect(nonString).toEqual({ transferredBytes: 0 });
    expect(nonString && "detail" in nonString).toBe(false);
  });

  it("maps remote_status rows into StatusRow and keeps errorCode precedence", async () => {
    mocks.state.slots = {
      gpu: {
        status: "disconnected",
        errorCode: "host_key_untrusted",
        lastError: "bad host key",
        stage: "probing",
      },
    };
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.statuses.gpu).toBeTruthy());
    expect(result.current.statuses.gpu).toEqual({
      status: "error",
      stage: "probing",
      lastError: "bad host key",
      errorCode: "host_key_untrusted",
      runningVersion: null,
      progress: null,
    });
  });

  it("maps status events including stage, reason as lastError and errorCode", async () => {
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() =>
      expect(mocks.listeners.has("app-server://status/gpu")).toBe(true),
    );
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: { state: "installing", stage: "downloading" },
      });
    });
    expect(result.current.statuses.gpu).toEqual({
      status: "installing",
      stage: "downloading",
      lastError: null,
      errorCode: null,
      runningVersion: null,
      progress: null,
    });
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: {
          state: "disconnected",
          reason: "auth failed",
          errorCode: "auth_failed",
        },
      });
    });
    expect(result.current.statuses.gpu).toEqual({
      status: "error",
      stage: null,
      lastError: "auth failed",
      errorCode: "auth_failed",
      runningVersion: null,
      progress: null,
    });
  });

  it("passes install progress through from remote_status snapshots and status events", async () => {
    mocks.state.slots = {
      gpu: {
        status: "installing",
        stage: "downloading",
        progress: {
          transferredBytes: 6_400_000,
          totalBytes: 15_200_000,
          bytesPerSec: 327680,
          resumed: true,
          mode: "delta-zstd",
        },
      },
    };
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.statuses.gpu).toBeTruthy());
    expect(result.current.statuses.gpu.progress).toEqual({
      transferredBytes: 6_400_000,
      totalBytes: 15_200_000,
      bytesPerSec: 327680,
      resumed: true,
      mode: "delta-zstd",
    });

    await waitFor(() =>
      expect(mocks.listeners.has("app-server://status/gpu")).toBe(true),
    );
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: {
          state: "installing",
          stage: "uploading",
          progress: {
            transferredBytes: 1024,
            totalBytes: 2048,
            bytesPerSec: 512,
          },
        },
      });
    });
    expect(result.current.statuses.gpu).toEqual({
      status: "installing",
      stage: "uploading",
      lastError: null,
      errorCode: null,
      runningVersion: null,
      progress: {
        transferredBytes: 1024,
        totalBytes: 2048,
        bytesPerSec: 512,
      },
    });

    // Malformed progress (missing transferredBytes) normalizes to null.
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: {
          state: "installing",
          stage: "probing",
          progress: { totalBytes: 100 },
        },
      });
    });
    expect(result.current.statuses.gpu.progress).toBeNull();
  });

  it("keeps status references stable when progress values are equal", async () => {
    mocks.state.slots = {
      gpu: {
        status: "installing",
        stage: "downloading",
        progress: { transferredBytes: 1024, totalBytes: 4096 },
      },
    };
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.statuses.gpu).toBeTruthy());
    await waitFor(() =>
      expect(mocks.listeners.has("app-server://status/gpu")).toBe(true),
    );
    const statusesRef = result.current.statuses;

    // A fresh event with the same progress values must not replace the record.
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: {
          state: "installing",
          stage: "downloading",
          progress: { transferredBytes: 1024, totalBytes: 4096 },
        },
      });
    });
    expect(result.current.statuses).toBe(statusesRef);

    // A different transferredBytes does replace it.
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: {
          state: "installing",
          stage: "downloading",
          progress: { transferredBytes: 2048, totalBytes: 4096 },
        },
      });
    });
    expect(result.current.statuses).not.toBe(statusesRef);
    expect(result.current.statuses.gpu.progress?.transferredBytes).toBe(2048);
  });

  it("passes runningVersion through from remote_status snapshots and status events", async () => {
    mocks.state.slots = {
      gpu: { status: "connected", runningVersion: "0.1.30" },
    };
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.statuses.gpu).toBeTruthy());
    expect(result.current.statuses.gpu.runningVersion).toBe("0.1.30");

    await waitFor(() =>
      expect(mocks.listeners.has("app-server://status/gpu")).toBe(true),
    );
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: { state: "connected", runningVersion: " 0.1.31 " },
      });
    });
    expect(result.current.statuses.gpu.runningVersion).toBe("0.1.31");

    // A status event without runningVersion (e.g. the disconnect the host emits)
    // clears the value instead of keeping the stale version around.
    act(() => {
      mocks.listeners.get("app-server://status/gpu")!({
        payload: { state: "disconnected" },
      });
    });
    expect(result.current.statuses.gpu.runningVersion).toBeNull();
  });

  it("keeps server and status references stable when content is unchanged", async () => {
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.servers).toHaveLength(1));
    const serversRef = result.current.servers;
    const statusesRef = result.current.statuses;
    await act(async () => {
      await result.current.refresh();
    });
    expect(result.current.servers).toBe(serversRef);
    expect(result.current.statuses).toBe(statusesRef);
  });
});

describe("useRemoteEnvironments remote workspaces", () => {
  it("updates servers when workspaces change and invokes add/remove commands", async () => {
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.servers).toHaveLength(1));
    expect(result.current.servers[0].workspaces).toEqual(["/a"]);

    await act(async () => {
      await result.current.addRemoteWorkspace("gpu", "/b");
    });
    expect(mocks.invoke).toHaveBeenCalledWith("remote_workspace_add", {
      serverId: "gpu",
      path: "/b",
    });
    expect(result.current.servers[0].workspaces).toEqual(["/a", "/b"]);

    await act(async () => {
      await result.current.removeRemoteWorkspace("gpu", "/a");
    });
    expect(mocks.invoke).toHaveBeenCalledWith("remote_workspace_remove", {
      serverId: "gpu",
      path: "/a",
    });
    expect(result.current.servers[0].workspaces).toEqual(["/b"]);
  });

  it("propagates add/remove errors to the caller", async () => {
    mocks.state.failAdd = true;
    mocks.state.failRemove = true;
    const { result } = renderHook(() => useRemoteEnvironments());
    await waitFor(() => expect(result.current.servers).toHaveLength(1));
    await expect(result.current.addRemoteWorkspace("gpu", "/x")).rejects.toThrow(
      "add boom",
    );
    await expect(result.current.removeRemoteWorkspace("gpu", "/a")).rejects.toThrow(
      "remove boom",
    );
  });
});
