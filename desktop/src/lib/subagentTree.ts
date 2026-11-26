/**
 * Folding the server's flat child list into the delegation tree the rail draws.
 *
 * The daemon hands the client one flat array per conversation; the nesting only
 * exists as `parentTaskId` edges. Recovering it here — as a pure function over
 * rows — keeps the component that paints the guides free of state logic, and
 * makes the interesting cases (orphans, self-parents, cycles) testable without a
 * DOM.
 *
 * Every malformed edge is cut rather than thrown on: the list is whatever the
 * daemon pushed, and a builder that hung or dropped a row would take the whole
 * panel down with it.
 */
import { subagentState, type SubagentRow } from "./subagents";

/** How many indent levels the rail draws before it switches to an `L4` badge. */
const MAX_VISUAL_DEPTH = 3;

export interface SubagentTreeNode {
  row: SubagentRow;
  /** Logical depth (0 for a top-level node). */
  depth: number;
  /** Visual indent depth: `min(depth, 3)`. */
  visualDepth: number;
  /** How many direct children this node has. */
  childCount: number;
  /** True when this is the last of its siblings (draws `└─` instead of `├─`). */
  isLastSibling: boolean;
  /**
   * Per visible level, whether that column keeps drawing its vertical line
   * because a later sibling follows. Length is always `visualDepth`.
   */
  ancestorGuides: boolean[];
  /** The direct parent, when it exists and is in the same list. */
  parent: SubagentRow | null;
}

/**
 * The parent edge of every row, with the edges that cannot be honoured removed.
 *
 * An edge survives only when it points at a different row present in the list;
 * a self-parent, an empty id, and a parent that is not there all mean "root".
 * Cycle-closing edges are cut afterwards by the caller, once they are known.
 */
function effectiveParents(rows: readonly SubagentRow[]): {
  order: SubagentRow[];
  byId: Map<string, SubagentRow>;
  parentOf: Map<string, string | null>;
} {
  // First occurrence wins for a duplicated id, so a malformed list cannot make
  // one row appear twice.
  const byId = new Map<string, SubagentRow>();
  for (const row of rows) if (!byId.has(row.taskId)) byId.set(row.taskId, row);

  const parentOf = new Map<string, string | null>();
  for (const row of byId.values()) {
    const parentId = row.parentTaskId;
    const usable =
      parentId !== null && parentId !== "" && parentId !== row.taskId && byId.has(parentId);
    parentOf.set(row.taskId, usable ? parentId : null);
  }
  return { order: [...byId.values()], byId, parentOf };
}

/**
 * Which rows sit on a parent cycle.
 *
 * Each row has at most one parent, so the graph is functional and one upward
 * walk per row finds every cycle: a node still marked "on the current path"
 * closes a loop, and the loop's members are the tail of that path. Each row is
 * visited and finalized once, so the whole scan stays linear.
 */
function rowsInCycles(order: readonly SubagentRow[], parentOf: Map<string, string | null>): Set<string> {
  const UNSEEN = 0;
  const ON_PATH = 1;
  const DONE = 2;
  const state = new Map<string, number>();
  const inCycle = new Set<string>();

  for (const { taskId } of order) {
    if ((state.get(taskId) ?? UNSEEN) !== UNSEEN) continue;

    const path: string[] = [];
    let current: string | null = taskId;
    while (current !== null && (state.get(current) ?? UNSEEN) === UNSEEN) {
      state.set(current, ON_PATH);
      path.push(current);
      current = parentOf.get(current) ?? null;
    }
    // Every ON_PATH node belongs to this walk (finished walks are DONE), so a
    // hit here is a loop that ends at `current`.
    if (current !== null && state.get(current) === ON_PATH) {
      for (let index = path.indexOf(current); index < path.length; index += 1) {
        inCycle.add(path[index]);
      }
    }
    for (const id of path) state.set(id, DONE);
  }
  return inCycle;
}

/**
 * Build the tree and flatten it in depth-first, server order.
 *
 * Sibling order is the server's array order and is never sorted: the rail's
 * order is how the user follows a delegation, and re-sorting by state would make
 * rows jump on every notification.
 */
export function buildSubagentTree(rows: readonly SubagentRow[]): SubagentTreeNode[] {
  if (rows.length === 0) return [];

  const { order, byId, parentOf } = effectiveParents(rows);

  // A row on a cycle loses its own edge — the only edges cut are the ones that
  // close a loop. Its children keep theirs, so a valid subtree hanging off a
  // cycle is still indented under the (now promoted) node instead of being
  // flattened with it.
  for (const taskId of rowsInCycles(order, parentOf)) parentOf.set(taskId, null);

  const childrenOf = new Map<string, SubagentRow[]>();
  const roots: SubagentRow[] = [];
  for (const row of order) {
    const parentId = parentOf.get(row.taskId) ?? null;
    if (parentId === null) {
      roots.push(row);
      continue;
    }
    const bucket = childrenOf.get(parentId);
    if (bucket === undefined) childrenOf.set(parentId, [row]);
    else bucket.push(row);
  }

  const out: SubagentTreeNode[] = [];
  const emitted = new Set<string>();

  const visit = (row: SubagentRow, depth: number, isLastSibling: boolean, guides: boolean[]): void => {
    // Defensive only: the edges are acyclic by now. A repeat would loop forever.
    if (emitted.has(row.taskId)) return;
    emitted.add(row.taskId);

    const parentId = parentOf.get(row.taskId) ?? null;
    const kids = childrenOf.get(row.taskId) ?? [];
    const visualDepth = Math.min(depth, MAX_VISUAL_DEPTH);

    out.push({
      row,
      depth,
      visualDepth,
      childCount: kids.length,
      isLastSibling,
      ancestorGuides: guides.slice(0, visualDepth),
      parent: parentId === null ? null : (byId.get(parentId) ?? null),
    });

    for (let index = 0; index < kids.length; index += 1) {
      // The child's column for this level keeps its line when another sibling of
      // this row follows, so the guide the row drew still has something below it.
      visit(kids[index], depth + 1, index === kids.length - 1, [
        ...guides.slice(0, visualDepth),
        !isLastSibling,
      ]);
    }
  };

  for (let index = 0; index < roots.length; index += 1) {
    visit(roots[index], 0, index === roots.length - 1, []);
  }

  return out;
}

/**
 * The nodes whose state still counts as in progress.
 *
 * The filter runs over the flattened tree rather than the raw rows so the
 * surviving nodes keep their `depth` and `visualDepth`, which is what the rail
 * draws its guide columns from: filtering rows instead would re-root a surviving
 * child at depth 0 and silently flatten the indentation the user was reading.
 */
export function filterActiveNodes(nodes: readonly SubagentTreeNode[]): SubagentTreeNode[] {
  return nodes.filter((node) => subagentState(node.row.state).active);
}
