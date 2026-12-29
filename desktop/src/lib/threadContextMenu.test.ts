import { describe, expect, it } from "vitest";
import type { ThreadSummary } from "./protocol";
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
    threads: ThreadSummary[],
    leadIds: ReadonlySet<string> = new Set(),
  ) {
    const threadsById = new Map<string, ThreadSummary>();
    for (const t of threads) {
      threadsById.set(t.thread_id, t);
    }
    return (targetIds: string[]) =>
      buildThreadMenuState({
        targetIds,
        threadsById,
        leadIds,
      });
  }

  it("computes single-thread menu state matching existing single-row semantics", () => {
    const build = setup([mkThread("t1", { tag: "red", pinned: true })]);

    const st = build(["t1"]);
    expect(st.isMulti).toBe(false);
    expect(st.count).toBe(1);
    expect(st.checkedTag).toBe("red");
    expect(st.canRename).toBe(true);
    expect("leaveGroups" in st).toBe(false);
    expect("joinableGroups" in st).toBe(false);
    expect(st.pinAction).toEqual({ nextPinned: false, targetIds: ["t1"], displayCount: 1 });
    expect(st.deleteTargetIds).toEqual(["t1"]);
    expect(st.forkTargetIds).toEqual(["t1"]);
  });

  it("handles checkedTag for same tag, all untagged, and mixed tags in multi-select", () => {
    const build = setup([
      mkThread("r1", { tag: "red" }),
      mkThread("r2", { tag: "red" }),
      mkThread("b1", { tag: "blue" }),
      mkThread("n1"),
      mkThread("n2"),
    ]);

    expect(build(["r1", "r2"]).checkedTag).toBe("red");
    expect(build(["n1", "n2"]).checkedTag).toBe("none");
    expect(build(["r1", "b1"]).checkedTag).toBeNull();
    expect(build(["r1", "n1"]).checkedTag).toBeNull();
  });

  it("pins only unpinned non-lead threads on mixed pin state, and unpins all when all pinned", () => {
    const build = setup(
      [
        mkThread("p1", { pinned: true }),
        mkThread("p2", { pinned: true }),
        mkThread("u1", { pinned: false }),
        mkThread("lead", { role: "lead", pinned: false }),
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
      [mkThread("l1", { role: "lead" }), mkThread("l2", { role: "lead" })],
      new Set(["l1", "l2"]),
    );

    const st = build(["l1", "l2"]);
    expect(st.pinAction).toBeNull();
    expect(st.deleteTargetIds).toEqual([]);
    expect(st.forkTargetIds).toEqual(["l1", "l2"]);
  });
});
