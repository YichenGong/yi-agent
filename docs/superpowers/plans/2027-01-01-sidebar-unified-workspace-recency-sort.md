# 左侧会话栏本地与已连接远程工作区统一混排 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在桌面端左侧会话栏中，将本地工作区与已连接的远程工作区放在同一列表中，按各自最新会话输入时间（`last_input_at || updated_at`）降序统一混排，空工作区次之、未连接远程工作区置底。

**Architecture:** 新增零副作用纯函数模块 `desktop/src/lib/sidebarWorkspaceOrder.ts` 负责三档分层与稳定排序；在 `desktop/src/components/ThreadSidebar.tsx` 中用 `useMemo` 调用该纯函数，并将原本上下分离的本地/远程两个工作区容器合并为一个统一容器渲染。不修改 `mergeUnifiedWorkspaces`、`WorkspaceBubble` 及任何后端代码或持久化文件。

**Tech Stack:** TypeScript, React, Vitest, Testing Library (`@testing-library/react`).

## Global Constraints

- 时间戳口径必须与服务端 `ThreadMeta::sort_key()` 及侧栏 `sidebarAge` 完全一致：优先 `last_input_at`，若未设置或为 `0` 则回落 `updated_at`，非法/非正数归 `0`。
- 三档分层严格固定：`tier 0` = 本地与 `connectionState === "connected"` 远程工作区中 `recency > 0` 者（按 `recency` 降序）；`tier 1` = 本地与 `connectionState === "connected"` 远程工作区中 `recency === 0` 者；`tier 2` = `connectionState !== "connected"` 的远程工作区。同档同分必须保持原始输入顺序（稳定排序）。
- 本地工作区的 `recency` 必须同时涵盖主根 `node.group.threads` 与所有附属根 `node.children[*].threads`。
- 不修改 `desktop/src/lib/unifiedWorkspace.ts`（保持 `WorkspaceBubble` 按本机/服务器分区的既有行为）。
- 不修改任何 Rust 后端代码与持久化文件（`workspaces.json` / `remote.json`）。
- 提交前必须满足 `cd desktop && npx tsc --noEmit` 以及 `cd yi-agent-rs && just ci-fast` 全绿。

---

### Task 1: 实现纯排序模块 `sidebarWorkspaceOrder` 及单元测试

**Files:**
- Create: `desktop/src/lib/sidebarWorkspaceOrder.ts`
- Create: `desktop/src/lib/sidebarWorkspaceOrder.test.ts`

**Interfaces:**
- Consumes:
  - `ThreadSummary`, `WorkspaceGroup` from `./protocol`
  - `NestedGroup` from `./workspaceGroups`
  - `UnifiedWorkspace` from `./unifiedWorkspace`
- Produces:
  - `export type RemoteUnifiedWorkspace = Extract<UnifiedWorkspace, { kind: "remote" }>`
  - `export type SidebarWorkspaceItem = { kind: "local"; node: NestedGroup } | { kind: "remote"; workspace: RemoteUnifiedWorkspace }`
  - `export function threadRecency(thread: ThreadSummary): number`
  - `export function maxThreadsRecency(threads: readonly ThreadSummary[]): number`
  - `export function orderSidebarWorkspaces(localNodes: readonly NestedGroup[], remoteNodes: readonly RemoteUnifiedWorkspace[], groupsBySlot?: Record<string, WorkspaceGroup[]>): SidebarWorkspaceItem[]`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/sidebarWorkspaceOrder.test.ts`:

```ts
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
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npm test -- src/lib/sidebarWorkspaceOrder.test.ts`
Expected: FAIL with module not found (`Cannot find module './sidebarWorkspaceOrder'`).

- [ ] **Step 3: Write minimal implementation**

Create `desktop/src/lib/sidebarWorkspaceOrder.ts`:

```ts
/**
 * 左侧会话栏工作区统一排序（纯函数、零副作用）。
 *
 * 将本地工作区（`NestedGroup`）与已连接的远程工作区放在同一列表里，按各自最新
 * 会话输入时间降序混排：
 * - tier 0：本地或已连接远程工作区，且至少有一条会话具备有效时间戳（`recency > 0`），
 *   按 `recency` 降序排列；
 * - tier 1：本地或已连接远程工作区，暂无会话或时间戳均为 0，保持原相对顺序；
 * - tier 2：未连接（`disconnected` / `connecting` / `installing` / `error`）的远程
 *   工作区，保持原相对顺序；连上并拉回会话列表后自动升入 tier 0/1。
 */

import type { ThreadSummary, WorkspaceGroup } from "./protocol";
import type { UnifiedWorkspace } from "./unifiedWorkspace";
import type { NestedGroup } from "./workspaceGroups";

export type RemoteUnifiedWorkspace = Extract<UnifiedWorkspace, { kind: "remote" }>;

export type SidebarWorkspaceItem =
  | { kind: "local"; node: NestedGroup }
  | { kind: "remote"; workspace: RemoteUnifiedWorkspace };

/**
 * 单条会话用于排序的时间戳。
 *
 * 与服务端 `ThreadMeta::sort_key()` 及侧栏 `sidebarAge` 同口径：优先取
 * `last_input_at`，未设置或为 0 时回落 `updated_at`；非正数或非有限数归 0。
 */
export function threadRecency(thread: ThreadSummary): number {
  const raw = thread.last_input_at || thread.updated_at || 0;
  return Number.isFinite(raw) && raw > 0 ? raw : 0;
}

export function maxThreadsRecency(threads: readonly ThreadSummary[]): number {
  let max = 0;
  for (const thread of threads) {
    const recency = threadRecency(thread);
    if (recency > max) max = recency;
  }
  return max;
}

function localNodeRecency(node: NestedGroup): number {
  let max = maxThreadsRecency(node.group.threads);
  for (const child of node.children) {
    const childMax = maxThreadsRecency(child.threads);
    if (childMax > max) max = childMax;
  }
  return max;
}

function remoteWorkspaceRecency(
  workspace: RemoteUnifiedWorkspace,
  groupsBySlot?: Record<string, WorkspaceGroup[]>,
): number {
  const slotGroups = groupsBySlot?.[workspace.serverId];
  if (!slotGroups || slotGroups.length === 0) return 0;
  let max = 0;
  for (const group of slotGroups) {
    if (group.workspace !== workspace.path) continue;
    const groupMax = maxThreadsRecency(group.threads);
    if (groupMax > max) max = groupMax;
  }
  return max;
}

interface RankedItem {
  item: SidebarWorkspaceItem;
  tier: 0 | 1 | 2;
  recency: number;
  originalIndex: number;
}

export function orderSidebarWorkspaces(
  localNodes: readonly NestedGroup[],
  remoteNodes: readonly RemoteUnifiedWorkspace[],
  groupsBySlot?: Record<string, WorkspaceGroup[]>,
): SidebarWorkspaceItem[] {
  const ranked: RankedItem[] = [];
  let index = 0;

  for (const node of localNodes) {
    const recency = localNodeRecency(node);
    ranked.push({
      item: { kind: "local", node },
      tier: recency > 0 ? 0 : 1,
      recency,
      originalIndex: index++,
    });
  }

  for (const workspace of remoteNodes) {
    if (workspace.connectionState !== "connected") {
      ranked.push({
        item: { kind: "remote", workspace },
        tier: 2,
        recency: 0,
        originalIndex: index++,
      });
      continue;
    }
    const recency = remoteWorkspaceRecency(workspace, groupsBySlot);
    ranked.push({
      item: { kind: "remote", workspace },
      tier: recency > 0 ? 0 : 1,
      recency,
      originalIndex: index++,
    });
  }

  ranked.sort((a, b) => {
    if (a.tier !== b.tier) return a.tier - b.tier;
    if (a.tier === 0 && a.recency !== b.recency) return b.recency - a.recency;
    return a.originalIndex - b.originalIndex;
  });

  return ranked.map((entry) => entry.item);
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npm test -- src/lib/sidebarWorkspaceOrder.test.ts`
Expected: PASS (all 7 tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/sidebarWorkspaceOrder.ts desktop/src/lib/sidebarWorkspaceOrder.test.ts
git commit -m "feat(desktop): add unified sidebar workspace recency sorter"
```

---

### Task 2: 在 `ThreadSidebar` 接入统一混排与单容器渲染并补全组件测试

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:21`, `desktop/src/components/ThreadSidebar.tsx:2530-2542`, `desktop/src/components/ThreadSidebar.tsx:3439-3450`
- Modify: `desktop/src/components/ThreadSidebar.remote.test.tsx:678-705`

**Interfaces:**
- Consumes:
  - `orderSidebarWorkspaces` from `../lib/sidebarWorkspaceOrder`
- Produces:
  - `ThreadSidebar` renders local and remote workspace nodes in a single `[data-workspace-list]` container ordered by `orderSidebarWorkspaces(nested.top, remoteNodes, groupsBySlot)`.

- [ ] **Step 1: Write failing component tests in `ThreadSidebar.remote.test.tsx`**

Append the following tests inside the `describe("ThreadSidebar remote workspaces", ...)` block in `desktop/src/components/ThreadSidebar.remote.test.tsx`:

```tsx
  it("mix-sorts local and connected remote workspaces by most recent input time and keeps disconnected remotes at the bottom", () => {
    const server2: EnvironmentServer = {
      id: "gpu-2",
      label: "训练机",
      host: "dev@train-box",
      workspaces: ["/srv/offline", "/srv/fresh"],
    };
    const { container } = renderSidebar({
      remoteEnabled: true,
      groups: [
        {
          workspace: "/local/old",
          exists: true,
          threads: [
            {
              thread_id: "l-old",
              cwd: "/local/old",
              model: "m",
              created_at: 100,
              updated_at: 100,
              last_input_at: 100,
              title: "local-old",
            },
          ],
        },
        {
          workspace: "/local/empty",
          exists: true,
          threads: [],
        },
        {
          workspace: "/local/mid",
          exists: true,
          threads: [
            {
              thread_id: "l-mid",
              cwd: "/local/mid",
              model: "m",
              created_at: 300,
              updated_at: 300,
              last_input_at: 300,
              title: "local-mid",
            },
          ],
        },
      ],
      workspaces: [
        { path: "/local/old", exists: true },
        { path: "/local/empty", exists: true },
        { path: "/local/mid", exists: true },
      ],
      unifiedWorkspaces: [
        remoteWorkspace({
          key: "remote:gpu-1:/srv/remote",
          slot: "gpu-1",
          serverId: "gpu-1",
          path: "/srv/remote",
          connectionState: "connected",
        }),
        remoteWorkspace({
          key: "remote:gpu-2:/srv/offline",
          slot: "gpu-2",
          serverId: "gpu-2",
          serverLabel: "训练机",
          serverHost: "dev@train-box",
          path: "/srv/offline",
          connectionState: "disconnected",
        }),
        remoteWorkspace({
          key: "remote:gpu-2:/srv/fresh",
          slot: "gpu-2",
          serverId: "gpu-2",
          serverLabel: "训练机",
          serverHost: "dev@train-box",
          path: "/srv/fresh",
          connectionState: "connected",
        }),
      ],
      groupsBySlot: {
        "gpu-1": [
          {
            workspace: "/srv/remote",
            exists: true,
            threads: [
              {
                thread_id: "r-mid-high",
                cwd: "/srv/remote",
                model: "m",
                created_at: 200,
                updated_at: 200,
                last_input_at: 200,
                title: "remote-200",
              },
            ],
          },
        ],
        "gpu-2": [
          {
            workspace: "/srv/fresh",
            exists: true,
            threads: [
              {
                thread_id: "r-top",
                cwd: "/srv/fresh",
                model: "m",
                created_at: 500,
                updated_at: 500,
                last_input_at: 500,
                title: "remote-500",
              },
            ],
          },
        ],
      },
      environmentServers: [SERVER, server2],
      environmentStatuses: {
        "gpu-1": { status: "connected" },
        "gpu-2": { status: "connected" },
      },
    });

    const headers = Array.from(
      container.querySelectorAll<HTMLElement>("[data-ws-header], [data-remote-workspace]"),
    ).map(
      (el) => el.getAttribute("data-ws-header") ?? el.getAttribute("data-remote-workspace"),
    );

    expect(headers).toEqual([
      "remote:gpu-2:/srv/fresh",
      "/local/mid",
      "remote:gpu-1:/srv/remote",
      "/local/old",
      "/local/empty",
      "remote:gpu-2:/srv/offline",
    ]);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npm test -- src/components/ThreadSidebar.remote.test.tsx`
Expected: FAIL because local workspaces are currently rendered strictly before all remote workspaces (`["/local/old", "/local/empty", "/local/mid", "remote:gpu-1:/srv/remote", ...]`).

- [ ] **Step 3: Wire `orderSidebarWorkspaces` into `ThreadSidebar.tsx` and merge the workspace list container**

1. In `desktop/src/components/ThreadSidebar.tsx` near line 21, import `orderSidebarWorkspaces`:
```ts
import { orderSidebarWorkspaces } from "../lib/sidebarWorkspaceOrder";
```

2. Right after `remoteNodes` (around line 2540), compute `orderedWorkspaces`:
```ts
  const orderedWorkspaces = useMemo(
    () => orderSidebarWorkspaces(nested.top, remoteNodes, groupsBySlot),
    [nested.top, remoteNodes, groupsBySlot],
  );
```

3. Replace the two separate workspace containers around lines 3439–3449:
```tsx
          <div className="space-y-2 [&>*+*]:border-t [&>*+*]:border-line">
            {nested.top.map(({ group: g, children }) => renderGroupNode(g, children, 0))}
          </div>
          {remoteNodes.length > 0 && (
            <div
              data-remote-workspaces=""
              className="mt-2 space-y-2 [&>*+*]:border-t [&>*+*]:border-line"
            >
              {remoteNodes.map((ws) => renderRemoteWorkspaceNode(ws))}
            </div>
          )}
```
with a single unified container:
```tsx
          <div
            data-workspace-list=""
            className="space-y-2 [&>*+*]:border-t [&>*+*]:border-line"
          >
            {orderedWorkspaces.map((item) =>
              item.kind === "local"
                ? renderGroupNode(item.node.group, item.node.children, 0)
                : renderRemoteWorkspaceNode(item.workspace),
            )}
          </div>
```

- [ ] **Step 4: Run tests, typecheck, and `just ci-fast` to verify**

Run:
```bash
cd desktop && npm test -- src/lib/sidebarWorkspaceOrder.test.ts src/components/ThreadSidebar.remote.test.tsx src/components/ThreadSidebar.test.tsx && npx tsc --noEmit
```
Expected: All tests PASS and `tsc --noEmit` exits 0.

Then run repo fast CI gate:
```bash
cd yi-agent-rs && just ci-fast
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.remote.test.tsx
git commit -m "feat(desktop): mix-sort local and connected remote workspaces in sidebar"
```
