import { describe, expect, it } from "vitest";
import type { SessionGroup, ThreadSummary, WorkspaceGroup } from "./protocol";
import { buildThreadMenuState, resolveContextMenuTargets } from "./threadContextMenu";

const mkThread = (
  id: string,
  opts: { cwd?: string; tag?: string | null; pinned?: boolean; role?: string } = {},
): ThreadSummary => ({
  thread_id: id,
  title: id,
  model: "test-model",
  cwd: opts.cwd ?? "/work/a",
  updated_at: 1000,
  created_at: 1000,
  tag: opts.tag ?? undefined,
  pinned: opts.pinned ?? false,
  role: opts.role,
});

describe("resolveContextMenuTargets", () => {
  it("returns clickedId alone when nothing is selected", () => {
    expect(resolveContextMenuTargets("b", new Set(), ["a", "b", "c"])).toEqual({
      targetIds: ["b"],
      clearSelection: false,
    });
  });

  it("returns all selected ids in visible order when right-clicking a selected row (>=2)", () => {
    expect(
      resolveContextMenuTargets("c", new Set(["c", "a"]), ["a", "b", "c", "a"]),
    ).toEqual({
      targetIds: ["a", "c"],
      clearSelection: false,
    });
  });

  it("appends selected ids missing from visibleThreadIds at the end", () => {
    expect(
      resolveContextMenuTargets("a", new Set(["x", "a", "b"]), ["a", "b"]),
    ).toEqual({
      targetIds: ["a", "b", "x"],
      clearSelection: false,
    });
  });

  it("clears selection and targets clickedId when right-clicking an unselected row during multi-select", () => {
    expect(
      resolveContextMenuTargets("b", new Set(["a", "c"]), ["a", "b", "c"]),
    ).toEqual({
      targetIds: ["b"],
      clearSelection: true,
    });
  });

  it("clears single selection when right-clicking a different row", () => {
    expect(
      resolveContextMenuTargets("b", new Set(["a"]), ["a", "b"]),
    ).toEqual({
      targetIds: ["b"],
      clearSelection: true,
    });
  });

  it("keeps single selection without clearing when right-clicking the same single selected row", () => {
    expect(
      resolveContextMenuTargets("a", new Set(["a"]), ["a", "b"]),
    ).toEqual({
      targetIds: ["a"],
      clearSelection: false,
    });
  });
});

describe("buildThreadMenuState", () => {
  function setup(
    workspaceGroups: WorkspaceGroup[],
    leadIds: ReadonlySet<string> = new Set(),
  ) {
    const threadsById = new Map<string, ThreadSummary>();
    const wsById = new Map<string, string>();
    for (const wg of workspaceGroups) {
      for (const t of wg.threads) {
        threadsById.set(t.thread_id, t);
        wsById.set(t.thread_id, wg.workspace);
      }
    }
    const groupsFor = (id: string) => {
      const res: { workspace: string; group: SessionGroup }[] = [];
      for (const wg of workspaceGroups) {
        for (const g of wg.groups ?? []) {
          if (g.threadIds.includes(id)) res.push({ workspace: wg.workspace, group: g });
        }
      }
      return res;
    };
    return (targetIds: string[]) =>
      buildThreadMenuState({
        targetIds,
        threadsById,
        workspaceOf: (id) => wsById.get(id) ?? null,
        groupsFor,
        workspaceGroups,
        leadIds,
      });
  }

  it("computes single-thread menu state matching existing single-row semantics", () => {
    const g1: SessionGroup = { id: "g1", name: "组一", description: "", threadIds: ["t1"] };
    const g2: SessionGroup = { id: "g2", name: "组二", description: "", threadIds: [] };
    const build = setup([
      {
        workspace: "/work/a",
        exists: true,
        threads: [mkThread("t1", { tag: "red", pinned: true })],
        groups: [g1, g2],
      },
    ]);

    const st = build(["t1"]);
    expect(st.isMulti).toBe(false);
    expect(st.count).toBe(1);
    expect(st.checkedTag).toBe("red");
    expect(st.canRename).toBe(true);
    expect(st.leaveGroups).toEqual([{ workspace: "/work/a", group: g1, removeIds: ["t1"] }]);
    expect(st.joinableGroups).toEqual([{ workspace: "/work/a", group: g2, addIds: ["t1"] }]);
    expect(st.pinAction).toEqual({ nextPinned: false, targetIds: ["t1"], displayCount: 1 });
    expect(st.deleteTargetIds).toEqual(["t1"]);
    expect(st.forkTargetIds).toEqual(["t1"]);
  });

  it("handles checkedTag for same tag, all untagged, and mixed tags in multi-select", () => {
    const build = setup([
      {
        workspace: "/work/a",
        exists: true,
        threads: [
          mkThread("r1", { tag: "red" }),
          mkThread("r2", { tag: "red" }),
          mkThread("b1", { tag: "blue" }),
          mkThread("n1"),
          mkThread("n2"),
        ],
      },
    ]);

    expect(build(["r1", "r2"]).checkedTag).toBe("red");
    expect(build(["n1", "n2"]).checkedTag).toBe("none");
    expect(build(["r1", "b1"]).checkedTag).toBeNull();
    expect(build(["r1", "n1"]).checkedTag).toBeNull();
  });

  it("aggregates leaveGroups across multiple groups and filters joinableGroups within same workspace", () => {
    const g1: SessionGroup = { id: "g1", name: "登录", description: "", threadIds: ["t1", "t9"] };
    const g2: SessionGroup = { id: "g2", name: "支付", description: "", threadIds: ["t2"] };
    const g3: SessionGroup = { id: "g3", name: "全部", description: "", threadIds: ["t1", "t2"] };
    const build = setup([
      {
        workspace: "/work/a",
        exists: true,
        threads: [mkThread("t1"), mkThread("t2"), mkThread("t9")],
        groups: [g1, g2, g3],
      },
    ]);

    const st = build(["t1", "t2"]);
    expect(st.isMulti).toBe(true);
    expect(st.canRename).toBe(false);
    expect(st.leaveGroups).toEqual([
      { workspace: "/work/a", group: g1, removeIds: ["t1"] },
      { workspace: "/work/a", group: g3, removeIds: ["t1", "t2"] },
      { workspace: "/work/a", group: g2, removeIds: ["t2"] },
    ]);
    // g3 already contains both t1 and t2 so it is not joinable; g1 misses t2, g2 misses t1.
    expect(st.joinableGroups).toEqual([
      { workspace: "/work/a", group: g1, addIds: ["t2"] },
      { workspace: "/work/a", group: g2, addIds: ["t1"] },
    ]);
  });

  it("hides joinableGroups when selected threads span multiple workspaces", () => {
    const gA: SessionGroup = { id: "gA", name: "A组", description: "", threadIds: [] };
    const build = setup([
      { workspace: "/work/a", exists: true, threads: [mkThread("t1", { cwd: "/work/a" })], groups: [gA] },
      { workspace: "/work/b", exists: true, threads: [mkThread("t2", { cwd: "/work/b" })], groups: [] },
    ]);

    expect(build(["t1", "t2"]).joinableGroups).toEqual([]);
  });

  it("pins only unpinned non-lead threads on mixed pin state, and unpins all when all pinned", () => {
    const build = setup(
      [
        {
          workspace: "/work/a",
          exists: true,
          threads: [
            mkThread("p1", { pinned: true }),
            mkThread("p2", { pinned: true }),
            mkThread("u1", { pinned: false }),
            mkThread("lead", { role: "lead", pinned: false }),
          ],
        },
      ],
      new Set(["lead"]),
    );

    // Mixed: p1 pinned, u1 unpinned, lead excluded -> pin only u1, displayCount = 2 (eligible)
    const mixed = build(["p1", "u1", "lead"]);
    expect(mixed.pinAction).toEqual({
      nextPinned: true,
      targetIds: ["u1"],
      displayCount: 2,
    });
    expect(mixed.deleteTargetIds).toEqual(["p1", "u1"]);
    expect(mixed.forkTargetIds).toEqual(["p1", "u1", "lead"]);

    // All non-lead pinned -> unpin both
    const allPinned = build(["p1", "p2", "lead"]);
    expect(allPinned.pinAction).toEqual({
      nextPinned: false,
      targetIds: ["p1", "p2"],
      displayCount: 2,
    });
  });

  it("hides pin and delete in multi-select when all selected threads are leads", () => {
    const build = setup(
      [
        {
          workspace: "/work/a",
          exists: true,
          threads: [mkThread("l1", { role: "lead" })],
        },
        {
          workspace: "/work/b",
          exists: true,
          threads: [mkThread("l2", { role: "lead" })],
        },
      ],
      new Set(["l1", "l2"]),
    );

    const st = build(["l1", "l2"]);
    expect(st.pinAction).toBeNull();
    expect(st.deleteTargetIds).toEqual([]);
    expect(st.forkTargetIds).toEqual(["l1", "l2"]);
  });
});
