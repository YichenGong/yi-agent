import { describe, expect, it } from "vitest";
import type { ThreadSummary, WorkspaceGroup } from "./protocol";
import type { NestedGroup } from "./workspaceGroups";
import {
  maxThreadsRecency,
  orderSidebarWorkspaces,
  threadRecency,
  type RemoteUnifiedWorkspace,
  type SidebarWorkspaceItem,
} from "./sidebarWorkspaceOrder";

function makeThread(
  id: string,
  cwd: string,
  overrides: Partial<ThreadSummary> = {},
): ThreadSummary {
  return {
    thread_id: id,
    cwd,
    model: "m",
    created_at: 0,
    updated_at: 0,
    title: id,
    ...overrides,
  };
}

function makeLocal(
  workspace: string,
  threads: ThreadSummary[],
  children: WorkspaceGroup[] = [],
): NestedGroup {
  return {
    group: { workspace, exists: true, threads },
    children,
  };
}

function makeRemote(
  serverId: string,
  path: string,
  connectionState = "connected",
): RemoteUnifiedWorkspace {
  return {
    kind: "remote",
    key: `remote:${serverId}:${path}`,
    slot: serverId,
    serverId,
    serverLabel: serverId,
    serverHost: `dev@${serverId}`,
    path,
    exists: true,
    connectionState,
  };
}

function itemKeys(items: SidebarWorkspaceItem[]): string[] {
  return items.map((item) =>
    item.kind === "local" ? item.node.group.workspace : item.workspace.key,
  );
}

describe("threadRecency and maxThreadsRecency", () => {
  it("prefers last_input_at over updated_at and falls back when 0 or undefined", () => {
    expect(
      threadRecency(makeThread("t1", "/a", { last_input_at: 500, updated_at: 900 })),
    ).toBe(500);
    expect(
      threadRecency(makeThread("t2", "/a", { last_input_at: 0, updated_at: 900 })),
    ).toBe(900);
    expect(
      threadRecency(makeThread("t3", "/a", { updated_at: 300 })),
    ).toBe(300);
    expect(
      threadRecency(makeThread("t4", "/a", { last_input_at: 0, updated_at: 0 })),
    ).toBe(0);
    expect(
      threadRecency(makeThread("t5", "/a", { updated_at: -10 })),
    ).toBe(0);
  });

  it("computes the maximum recency across threads and returns 0 for empty lists", () => {
    expect(maxThreadsRecency([])).toBe(0);
    expect(
      maxThreadsRecency([
        makeThread("t1", "/a", { last_input_at: 100, updated_at: 50 }),
        makeThread("t2", "/a", { updated_at: 250 }),
        makeThread("t3", "/a", { last_input_at: 180, updated_at: 999 }),
      ]),
    ).toBe(250);
  });
});

describe("orderSidebarWorkspaces", () => {
  it("mix-sorts local and connected remote workspaces by most recent thread timestamp descending", () => {
    const locals = [
      makeLocal("/local/older", [makeThread("l1", "/local/older", { last_input_at: 100 })]),
      makeLocal("/local/newest", [makeThread("l2", "/local/newest", { last_input_at: 500 })]),
    ];
    const remotes = [
      makeRemote("gpu-1", "/srv/a", "connected"),
      makeRemote("gpu-1", "/srv/b", "connected"),
      makeRemote("gpu-2", "/srv/c", "connected"),
    ];
    const groupsBySlot: Record<string, WorkspaceGroup[]> = {
      "gpu-1": [
        {
          workspace: "/srv/a",
          exists: true,
          threads: [makeThread("ra", "/srv/a", { last_input_at: 200 })],
        },
        {
          workspace: "/srv/b",
          exists: true,
          threads: [makeThread("rb", "/srv/b", { last_input_at: 400 })],
        },
      ],
      "gpu-2": [
        {
          workspace: "/srv/c",
          exists: true,
          threads: [makeThread("rc", "/srv/c", { updated_at: 600 })],
        },
      ],
    };

    const ordered = orderSidebarWorkspaces(locals, remotes, groupsBySlot);
    expect(itemKeys(ordered)).toEqual([
      "remote:gpu-2:/srv/c",
      "/local/newest",
      "remote:gpu-1:/srv/b",
      "remote:gpu-1:/srv/a",
      "/local/older",
    ]);
  });

  it("includes linked child root threads when computing a local workspace recency", () => {
    const locals = [
      makeLocal(
        "/local/primary",
        [makeThread("p1", "/local/primary", { last_input_at: 50 })],
        [
          {
            workspace: "/local/primary/sub",
            exists: true,
            threads: [makeThread("c1", "/local/primary/sub", { last_input_at: 900 })],
          },
        ],
      ),
    ];
    const remotes = [makeRemote("gpu-1", "/srv/a", "connected")];
    const groupsBySlot: Record<string, WorkspaceGroup[]> = {
      "gpu-1": [
        {
          workspace: "/srv/a",
          exists: true,
          threads: [makeThread("ra", "/srv/a", { last_input_at: 300 })],
        },
      ],
    };

    const ordered = orderSidebarWorkspaces(locals, remotes, groupsBySlot);
    expect(itemKeys(ordered)).toEqual(["/local/primary", "remote:gpu-1:/srv/a"]);
  });

  it("places empty active workspaces in tier 1 and non-connected remotes in tier 2, preserving relative order", () => {
    const locals = [
      makeLocal("/local/empty-1", []),
      makeLocal("/local/active", [makeThread("l1", "/local/active", { last_input_at: 100 })]),
      makeLocal("/local/empty-2", [makeThread("l0", "/local/empty-2", { updated_at: 0 })]),
    ];
    const remotes = [
      makeRemote("gpu-1", "/srv/offline", "disconnected"),
      makeRemote("gpu-1", "/srv/connecting", "connecting"),
      makeRemote("gpu-2", "/srv/empty-connected", "connected"),
      makeRemote("gpu-2", "/srv/active-connected", "connected"),
      makeRemote("gpu-3", "/srv/error", "error"),
    ];
    const groupsBySlot: Record<string, WorkspaceGroup[]> = {
      "gpu-1": [
        // Even if stale groups exist in memory for a disconnected slot, it must stay in tier 2.
        {
          workspace: "/srv/offline",
          exists: true,
          threads: [makeThread("stale", "/srv/offline", { last_input_at: 9999 })],
        },
      ],
      "gpu-2": [
        { workspace: "/srv/empty-connected", exists: true, threads: [] },
        {
          workspace: "/srv/active-connected",
          exists: true,
          threads: [makeThread("ra", "/srv/active-connected", { last_input_at: 200 })],
        },
      ],
    };

    const ordered = orderSidebarWorkspaces(locals, remotes, groupsBySlot);
    expect(itemKeys(ordered)).toEqual([
      "remote:gpu-2:/srv/active-connected",
      "/local/active",
      "/local/empty-1",
      "/local/empty-2",
      "remote:gpu-2:/srv/empty-connected",
      "remote:gpu-1:/srv/offline",
      "remote:gpu-1:/srv/connecting",
      "remote:gpu-3:/srv/error",
    ]);
  });

  it("preserves original order when timestamps tie", () => {
    const locals = [
      makeLocal("/local/a", [makeThread("la", "/local/a", { last_input_at: 300 })]),
      makeLocal("/local/b", [makeThread("lb", "/local/b", { last_input_at: 300 })]),
    ];
    const remotes = [makeRemote("gpu-1", "/srv/a", "connected")];
    const groupsBySlot: Record<string, WorkspaceGroup[]> = {
      "gpu-1": [
        {
          workspace: "/srv/a",
          exists: true,
          threads: [makeThread("ra", "/srv/a", { last_input_at: 300 })],
        },
      ],
    };

    const ordered = orderSidebarWorkspaces(locals, remotes, groupsBySlot);
    expect(itemKeys(ordered)).toEqual(["/local/a", "/local/b", "remote:gpu-1:/srv/a"]);
  });

  it("promotes a remote workspace once its connectionState becomes connected", () => {
    const locals = [
      makeLocal("/local/a", [makeThread("la", "/local/a", { last_input_at: 100 })]),
    ];
    const groupsBySlot: Record<string, WorkspaceGroup[]> = {
      "gpu-1": [
        {
          workspace: "/srv/a",
          exists: true,
          threads: [makeThread("ra", "/srv/a", { last_input_at: 500 })],
        },
      ],
    };

    const whileDisconnected = orderSidebarWorkspaces(
      locals,
      [makeRemote("gpu-1", "/srv/a", "disconnected")],
      groupsBySlot,
    );
    expect(itemKeys(whileDisconnected)).toEqual(["/local/a", "remote:gpu-1:/srv/a"]);

    const onceConnected = orderSidebarWorkspaces(
      locals,
      [makeRemote("gpu-1", "/srv/a", "connected")],
      groupsBySlot,
    );
    expect(itemKeys(onceConnected)).toEqual(["remote:gpu-1:/srv/a", "/local/a"]);
  });
});
