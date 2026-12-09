/** @vitest-environment jsdom */
import { afterEach, describe, expect, it } from "vitest";
import type { StorageLike } from "./remoteConfig";
import {
  EXPANDED_WORKSPACES_STORAGE_KEY,
  loadExpandedWorkspaces,
  removeExpandedWorkspace,
  saveExpandedWorkspaces,
} from "./workspaceExpansion";

afterEach(() => {
  localStorage.clear();
});

function throwingStorage(err: Error): StorageLike {
  return {
    getItem: () => {
      throw err;
    },
    setItem: () => {
      throw err;
    },
    removeItem: () => {
      throw err;
    },
  };
}

describe("workspaceExpansion", () => {
  it("returns an empty set when storage has no entry", () => {
    expect(loadExpandedWorkspaces()).toEqual(new Set());
  });

  it("round-trips expanded workspace paths", () => {
    saveExpandedWorkspaces(new Set(["/work/projA", "/work/projB"]));
    expect(loadExpandedWorkspaces()).toEqual(new Set(["/work/projA", "/work/projB"]));
  });

  it("returns an empty set for corrupt JSON or non-array payloads", () => {
    for (const raw of ["{not json", "null", "123", '"abc"', '{"a":1}']) {
      localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, raw);
      expect(loadExpandedWorkspaces()).toEqual(new Set());
    }
  });

  it("filters out invalid entries and deduplicates valid workspace paths", () => {
    localStorage.setItem(
      EXPANDED_WORKSPACES_STORAGE_KEY,
      JSON.stringify(["/work/projA", "", null, 42, "/work/projA", "/work/projB", {}]),
    );
    expect(loadExpandedWorkspaces()).toEqual(new Set(["/work/projA", "/work/projB"]));
  });

  it("degrades silently when storage throws on read or write", () => {
    const blocked = throwingStorage(new Error("blocked"));
    expect(loadExpandedWorkspaces(blocked)).toEqual(new Set());
    expect(() => saveExpandedWorkspaces(new Set(["/work/projA"]), blocked)).not.toThrow();
    expect(() => removeExpandedWorkspace("/work/projA", blocked)).not.toThrow();
  });

  it("removes a single workspace path without touching others", () => {
    saveExpandedWorkspaces(new Set(["/work/projA", "/work/projB"]));
    removeExpandedWorkspace("/work/projA");
    expect(loadExpandedWorkspaces()).toEqual(new Set(["/work/projB"]));
  });

  it("does not write when removing a workspace that is not stored", () => {
    let writes = 0;
    const map = new Map<string, string>();
    const s: StorageLike = {
      getItem: (k) => map.get(k) ?? null,
      setItem: (k, v) => {
        writes += 1;
        map.set(k, v);
      },
      removeItem: (k) => void map.delete(k),
    };
    removeExpandedWorkspace("/work/absent", s);
    expect(writes).toBe(0);
  });
});
