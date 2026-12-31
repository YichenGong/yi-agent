import { describe, expect, it } from "vitest";

import type { StatusRow } from "../hooks/useRemoteEnvironments";
import type { RemoteServerView } from "../RemoteSettings";
import type { Workspace } from "./protocol";
import { LOCAL_SLOT } from "./slots";
import {
  mergeUnifiedWorkspaces,
  parseWorkspaceKey,
  remoteWorkspaceKey,
} from "./unifiedWorkspace";

function server(overrides: Partial<RemoteServerView> = {}): RemoteServerView {
  return {
    id: "gpu",
    label: "GPU 服务器",
    host: "dev@10.0.0.5",
    ...overrides,
  };
}

function local(path: string, exists = true, linked_to?: string | null): Workspace {
  return linked_to === undefined ? { path, exists } : { path, exists, linked_to };
}

function live(path: string, exists = true): Workspace {
  return { path, exists };
}

describe("remoteWorkspaceKey / parseWorkspaceKey", () => {
  it("composes `remote:<serverId>:<path>` and round-trips through parse", () => {
    const key = remoteWorkspaceKey("gpu", "/home/dev/project");
    expect(key).toBe("remote:gpu:/home/dev/project");
    expect(parseWorkspaceKey(key)).toEqual({
      kind: "remote",
      serverId: "gpu",
      path: "/home/dev/project",
    });
  });

  it("preserves colons inside the remote path", () => {
    const key = remoteWorkspaceKey("gpu", "/home/dev/a:b");
    expect(parseWorkspaceKey(key)).toEqual({
      kind: "remote",
      serverId: "gpu",
      path: "/home/dev/a:b",
    });
  });

  it("treats non-remote keys as local paths", () => {
    expect(parseWorkspaceKey("/home/dev/project")).toEqual({
      kind: "local",
      path: "/home/dev/project",
    });
    // A bare `remote:` prefix without a server separator is not a remote key.
    expect(parseWorkspaceKey("remote:/home/dev/project")).toEqual({
      kind: "local",
      path: "remote:/home/dev/project",
    });
    // A remote key with an empty path (`remote:gpu:`) is not a remote key either.
    expect(parseWorkspaceKey("remote:gpu:")).toEqual({
      kind: "local",
      path: "remote:gpu:",
    });
  });
});

describe("mergeUnifiedWorkspaces", () => {
  it("keeps local workspaces in order with key === path and kind local", () => {
    const result = mergeUnifiedWorkspaces(
      [local("/a", true), local("/b", false, "/a")],
      false,
      [],
      {},
      {},
    );
    expect(result).toEqual([
      {
        kind: "local",
        key: "/a",
        slot: LOCAL_SLOT,
        path: "/a",
        exists: true,
        linked_to: undefined,
      },
      {
        kind: "local",
        key: "/b",
        slot: LOCAL_SLOT,
        path: "/b",
        exists: false,
        linked_to: "/a",
      },
    ]);
  });

  it("returns only locals when remoteEnabled is false", () => {
    const result = mergeUnifiedWorkspaces(
      [local("/a")],
      false,
      [server({ workspaces: ["/remote/x"] })],
      { gpu: { status: "connected" } },
      { gpu: [live("/remote/x")] },
    );
    expect(result).toHaveLength(1);
    expect(result[0]).toMatchObject({ kind: "local", path: "/a" });
  });

  it("maps remote workspaces with server label, key and connection state", () => {
    const statuses: Record<string, StatusRow> = {
      gpu: {
        status: "installing",
        stage: "downloading",
        lastError: "boom",
        errorCode: "host_key_untrusted",
      },
    };
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a"] })],
      statuses,
      {},
    );
    expect(result).toEqual([
      {
        kind: "remote",
        key: "remote:gpu:/srv/a",
        slot: "gpu",
        serverId: "gpu",
        serverLabel: "GPU 服务器",
        serverHost: "dev@10.0.0.5",
        path: "/srv/a",
        exists: true,
        // errorCode wins over the raw `installing` state.
        connectionState: "error",
        stage: "downloading",
        lastError: "boom",
        errorCode: "host_key_untrusted",
        progress: null,
      },
    ]);
  });

  it("passes install progress through to the remote workspace", () => {
    const progress = {
      transferredBytes: 6_400_000,
      totalBytes: 15_200_000,
      bytesPerSec: 327680,
      resumed: true,
      mode: "delta-zstd",
    };
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a"] })],
      {
        gpu: {
          status: "installing",
          stage: "downloading",
          progress,
        },
      },
      {},
    );
    expect(result[0]).toMatchObject({
      kind: "remote",
      connectionState: "installing",
      stage: "downloading",
      progress,
    });
  });

  it("reports live connection state when there is no error code", () => {
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a"] })],
      {
        gpu: { status: "installing", stage: "uploading" },
        other: { status: "connected" },
      },
      {},
    );
    expect(result[0]).toMatchObject({
      connectionState: "installing",
      stage: "uploading",
      lastError: null,
      errorCode: null,
    });
  });

  it("falls back to disconnected when status is missing", () => {
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a"] })],
      {},
      {},
    );
    expect(result[0]).toMatchObject({
      connectionState: "disconnected",
      stage: null,
      lastError: null,
      errorCode: null,
    });
  });

  it("falls back to host when server label is blank", () => {
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ label: "   ", workspaces: ["/srv/a"] })],
      {},
      {},
    );
    expect(result[0]).toMatchObject({
      serverLabel: "dev@10.0.0.5",
      serverHost: "dev@10.0.0.5",
    });
  });

  it("dedupes persisted and live paths, preferring live exists when the listing was fetched", () => {
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a", "/srv/b"] })],
      { gpu: { status: "connected" } },
      {
        gpu: [
          live("/srv/a", true),
          live("/srv/b", false),
          live("/srv/live-only", false),
        ],
      },
    );
    expect(result.map((w) => [w.path, w.exists])).toEqual([
      ["/srv/a", true],
      ["/srv/b", false],
      ["/srv/live-only", false],
    ]);
    expect(result.map((w) => w.key)).toEqual([
      "remote:gpu:/srv/a",
      "remote:gpu:/srv/b",
      "remote:gpu:/srv/live-only",
    ]);
  });

  it("marks a persisted-only path absent from a fetched live listing as missing", () => {
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a", "/srv/gone"] })],
      { gpu: { status: "connected" } },
      { gpu: [live("/srv/a", true)] },
    );
    expect(result.map((w) => [w.path, w.exists])).toEqual([
      ["/srv/a", true],
      ["/srv/gone", false],
    ]);
  });

  it("keeps persisted paths existing when no live listing has been fetched", () => {
    const result = mergeUnifiedWorkspaces(
      [],
      true,
      [server({ workspaces: ["/srv/a"] })],
      { gpu: { status: "disconnected" } },
      {},
    );
    expect(result.map((w) => [w.path, w.exists])).toEqual([["/srv/a", true]]);
  });

  it("lists locals first, then each server's workspaces in server order", () => {
    const result = mergeUnifiedWorkspaces(
      [local("/local")],
      true,
      [
        server({ id: "gpu", label: "GPU", workspaces: ["/gpu/a"] }),
        server({ id: "cpu", label: "CPU", host: "u@cpu", workspaces: ["/cpu/a"] }),
      ],
      {},
      {},
    );
    expect(result.map((w) => w.key)).toEqual([
      "/local",
      "remote:gpu:/gpu/a",
      "remote:cpu:/cpu/a",
    ]);
  });

  it("ignores servers with no workspaces anywhere", () => {
    const result = mergeUnifiedWorkspaces([], true, [server()], {}, {});
    expect(result).toEqual([]);
  });
});
