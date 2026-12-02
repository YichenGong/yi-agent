/**
 * The rail renders a delegated tree, not a flat list. Folding the server's flat
 * `children` array into that tree is a pure state problem — sibling order,
 * indentation guides and cycle defence all have exactly one right answer — so it
 * is tested here without a DOM, separately from the component that draws it.
 *
 * The malformed cases (orphan, self-parent, cycles) are the point of this file:
 * production data is whatever the daemon pushed, and a tree builder that hangs
 * on `a -> b -> a` would freeze the whole panel.
 */
import { describe, expect, it } from "vitest";

import type { SubagentRow } from "./subagents";
import { buildSubagentTree, filterActiveNodes, type SubagentTreeNode } from "./subagentTree";

const ZERO = { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 };

function row(taskId: string, parentTaskId: string | null = null, state = "running"): SubagentRow {
  return {
    taskId,
    objective: `objective of ${taskId}`,
    state,
    lastStep: null,
    finished: false,
    parentTaskId,
    usage: ZERO,
    subagentRole: null,
    model: null,
  };
}

/** Compact shape string, so a wrong tree fails with a readable diff. */
function shape(nodes: readonly SubagentTreeNode[]): string[] {
  return nodes.map(
    (node) =>
      `${node.row.taskId}:d${node.depth}/v${node.visualDepth}` +
      `${node.isLastSibling ? "*" : ""}` +
      `/${node.childCount}` +
      `/p${node.parent === null ? "-" : node.parent.taskId}` +
      `/g${node.ancestorGuides.map((guide) => (guide ? "|" : ".")).join("")}`,
  );
}

describe("buildSubagentTree", () => {
  it("returns no nodes for no rows", () => {
    expect(buildSubagentTree([])).toEqual([]);
  });

  it("makes a lone row a top-level last sibling with no guides", () => {
    const nodes = buildSubagentTree([row("a")]);
    expect(shape(nodes)).toEqual(["a:d0/v0*/0/p-/g"]);
    expect(nodes[0].ancestorGuides).toEqual([]);
    expect(nodes[0].parent).toBeNull();
  });

  it("keeps the server's order among siblings and marks only the last one", () => {
    const nodes = buildSubagentTree([row("a"), row("b"), row("c")]);
    expect(shape(nodes)).toEqual(["a:d0/v0/0/p-/g", "b:d0/v0/0/p-/g", "c:d0/v0*/0/p-/g"]);
  });

  it("nests children under their parent in depth-first order, keeping sibling order", () => {
    const rows = [
      row("a"),
      row("b", "a"),
      row("d", "b"),
      row("c", "a"),
      row("e"),
    ];
    const nodes = buildSubagentTree(rows);
    expect(shape(nodes)).toEqual([
      "a:d0/v0/2/p-/g",
      // `a` is not the last root, so its children column keeps drawing a line.
      "b:d1/v1/1/pa/g|",
      "d:d2/v2*/0/pb/g||",
      "c:d1/v1*/0/pa/g|",
      "e:d0/v0*/0/p-/g",
    ]);
    expect(nodes.map((node) => node.row)).toEqual([rows[0], rows[1], rows[2], rows[3], rows[4]]);
  });

  it("keeps depth truthful past three levels while clamping only visualDepth", () => {
    const rows = [
      row("a"),
      row("b", "a"),
      row("c", "b"),
      row("d", "c"),
      row("e", "d"),
      row("f", "e"),
    ];
    const nodes = buildSubagentTree(rows);
    expect(nodes.map((node) => node.depth)).toEqual([0, 1, 2, 3, 4, 5]);
    expect(nodes.map((node) => node.visualDepth)).toEqual([0, 1, 2, 3, 3, 3]);
    // Guides are drawn per visible level, so they stop growing at three.
    expect(nodes.map((node) => node.ancestorGuides.length)).toEqual([0, 1, 2, 3, 3, 3]);
    // Each level holds a single child, so no column has a following sibling.
    for (const node of nodes) {
      expect(node.ancestorGuides.every((guide) => guide === false)).toBe(true);
    }
    expect(shape(nodes)[shape(nodes).length - 1]).toBe("f:d5/v3*/0/pe/g...");
  });

  it("promotes an orphan whose parent is not in the list", () => {
    const nodes = buildSubagentTree([row("x", "ghost"), row("y", "x")]);
    expect(shape(nodes)).toEqual(["x:d0/v0*/1/p-/g", "y:d1/v1*/0/px/g."]);
    expect(nodes[0].parent).toBeNull();
  });

  it("treats an empty parent id as absent rather than a real parent", () => {
    const nodes = buildSubagentTree([row("x", "")]);
    expect(shape(nodes)).toEqual(["x:d0/v0*/0/p-/g"]);
  });

  it("treats a self-parented row as a top-level node", () => {
    const nodes = buildSubagentTree([row("a"), row("loop", "loop"), row("kid", "loop")]);
    expect(shape(nodes)).toEqual([
      "a:d0/v0/0/p-/g",
      // The self edge is cut, so `loop` is a root and its child still attaches.
      "loop:d0/v0*/1/p-/g",
      "kid:d1/v1*/0/ploop/g.",
    ]);
  });

  it("breaks a two-node cycle without dropping rows or looping forever", () => {
    const rows = [row("a", "b"), row("b", "a"), row("c", "b"), row("root")];
    const nodes = buildSubagentTree(rows);
    // Both cycle members are promoted: the loop's edges are cut, but `c`'s edge
    // to `b` is not part of the loop and survives.
    expect(shape(nodes)).toEqual([
      "a:d0/v0/0/p-/g",
      "b:d0/v0/1/p-/g",
      "c:d1/v1*/0/pb/g|",
      "root:d0/v0*/0/p-/g",
    ]);
    expect(nodes.map((node) => node.row.taskId)).toHaveLength(rows.length);
    expect(new Set(nodes.map((node) => node.row.taskId))).toEqual(new Set(["a", "b", "c", "root"]));
  });

  it("breaks a longer cycle the same way", () => {
    const rows = [row("a", "c"), row("b", "a"), row("c", "b"), row("tail", "c")];
    const nodes = buildSubagentTree(rows);
    expect(nodes.map((node) => node.row.taskId)).toEqual(["a", "b", "c", "tail"]);
    expect(nodes.map((node) => node.depth)).toEqual([0, 0, 0, 1]);
    expect(nodes[nodes.length - 1].parent?.taskId).toBe("c");
  });

  it("emits every input row exactly once even when the list is malformed", () => {
    const rows = [
      row("a"),
      row("b", "a"),
      row("a2", "a"),
      row("self", "self"),
      row("cyc1", "cyc2"),
      row("cyc2", "cyc1"),
      row("orphan", "missing"),
      row("deep", "cyc1"),
    ];
    const nodes = buildSubagentTree(rows);
    expect(nodes).toHaveLength(rows.length);
    expect(nodes.map((node) => node.row.taskId).sort()).toEqual(
      rows.map((item) => item.taskId).sort(),
    );
    // A row must never be its own parent, and depth must never go negative.
    for (const node of nodes) {
      expect(node.depth).toBeGreaterThanOrEqual(0);
      expect(node.parent?.taskId).not.toBe(node.row.taskId);
      expect(node.visualDepth).toBe(Math.min(node.depth, 3));
    }
  });

  it("does not mutate the rows it is given", () => {
    const rows = [row("a"), row("b", "a")];
    const snapshot = rows.map((item) => ({ ...item }));
    buildSubagentTree(rows);
    expect(rows).toEqual(snapshot);
  });

  it("counts only direct children", () => {
    const nodes = buildSubagentTree([row("a"), row("b", "a"), row("c", "b")]);
    expect(nodes.map((node) => node.childCount)).toEqual([1, 1, 0]);
  });

  it("emits a parent before its child even when the server listed the child first", () => {
    const nodes = buildSubagentTree([row("b", "a"), row("a")]);
    expect(shape(nodes)).toEqual(["a:d0/v0*/1/p-/g", "b:d1/v1*/0/pa/g."]);
  });

  it("keeps one node per task id, since the rail keys rows by it", () => {
    // A duplicated id would be a React key collision and would double-count in
    // the summary bar, so the first occurrence wins.
    const nodes = buildSubagentTree([row("a", null, "running"), row("a", null, "completed")]);
    expect(nodes).toHaveLength(1);
    expect(nodes[0].row.state).toBe("running");
  });
});

describe("filterActiveNodes", () => {
  it("keeps only the live states and preserves tree order", () => {
    const nodes = buildSubagentTree([
      row("a", null, "running"),
      row("b", "a", "completed"),
      row("c", "a", "waiting_for_permission"),
      row("d"),
    ]);
    const active = filterActiveNodes(nodes);
    expect(active.map((node) => node.row.taskId)).toEqual(["a", "c", "d"]);
  });

  it("keeps each surviving node's parent reference for the lightweight header", () => {
    const nodes = buildSubagentTree([
      row("a"),
      row("b", "a", "completed"),
      row("c", "a", "waiting_for_permission"),
    ]);
    const active = filterActiveNodes(nodes);
    expect(active.map((node) => node.row.taskId)).toEqual(["a", "c"]);
    expect(active[1].parent).toBe(nodes[0].row);
    expect(active[1].depth).toBe(1);
  });

  it("drops paused, queued-terminal and unknown states, and returns [] when nothing is live", () => {
    const nodes = buildSubagentTree([
      row("a", null, "paused"),
      row("b", null, "completed_no_changes"),
      row("c", null, "future_state"),
    ]);
    expect(filterActiveNodes(nodes)).toEqual([]);
    expect(filterActiveNodes([])).toEqual([]);
  });

  it("counts queued and every wait state as live", () => {
    const nodes = buildSubagentTree([
      row("q", null, "queued"),
      row("r", null, "waiting_for_resource"),
      row("s", null, "waiting_for_children"),
    ]);
    expect(filterActiveNodes(nodes).map((node) => node.row.taskId)).toEqual(["q", "r", "s"]);
  });
});
