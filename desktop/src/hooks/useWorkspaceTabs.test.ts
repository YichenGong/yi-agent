/** @vitest-environment jsdom */
/**
 * `useWorkspaceTabs` 的纯状态转移与按会话隔离契约。
 *
 * 这层是右栏浏览器式多标签的唯一状态来源：纯函数负责所有跳转（单例去重、
 * 文件标签去重、关闭时选邻居、最后一个标签回退到新标签页），hook 只负责
 * 把每个 `threadId` 的 `ThreadWorkspaceState` 存在内存里，切会话再切回来
 * 标签原样还在。断言全部用返回值上的 id / 字段，不依赖内部写入方式。
 */
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import {
  activateTab,
  closeFileTabsByPathInState,
  closeTab,
  createInitialWorkspaceState,
  openFileTab,
  openNewTab,
  openSingletonTab,
  pinFileTab,
  refreshActiveFileTab,
  remapFileTabPathsInState,
  removeSingletonTab,
  removeSingletonTabEverywhere,
  setFileTabDirty,
  useWorkspaceTabs,
  type ThreadWorkspaceState,
  type WorkspaceTab,
} from "./useWorkspaceTabs";

afterEach(cleanup);

function kinds(state: ThreadWorkspaceState): string[] {
  return state.tabs.map((tab) => tab.kind);
}

function activeTab(state: ThreadWorkspaceState): WorkspaceTab {
  const tab = state.tabs.find((t) => t.id === state.activeTabId);
  if (!tab) throw new Error(`active tab ${state.activeTabId} missing from state`);
  return tab;
}

describe("createInitialWorkspaceState", () => {
  it("starts with a single active new_tab", () => {
    const state = createInitialWorkspaceState();
    expect(state.tabs).toHaveLength(1);
    expect(state.tabs[0].kind).toBe("new_tab");
    expect(state.activeTabId).toBe(state.tabs[0].id);
  });
});

describe("openNewTab", () => {
  it("appends and activates a fresh launcher tab", () => {
    const initial = createInitialWorkspaceState();
    const next = openNewTab(initial);
    expect(kinds(next)).toEqual(["new_tab", "new_tab"]);
    expect(new Set(next.tabs.map((t) => t.id)).size).toBe(2);
    expect(next.activeTabId).toBe(next.tabs[1].id);
    expect(next.tabs[0]).toBe(initial.tabs[0]);
  });
});

describe("openSingletonTab", () => {
  it("replaces the active new_tab in place", () => {
    const initial = createInitialWorkspaceState();

    const replacedOnly = openSingletonTab(initial, "files");
    expect(replacedOnly.tabs).toHaveLength(1);
    expect(replacedOnly.tabs[0].kind).toBe("files");
    expect(replacedOnly.activeTabId).toBe(replacedOnly.tabs[0].id);

    const twoLaunchers = openNewTab(initial);
    const replacedSecond = openSingletonTab(twoLaunchers, "files");
    expect(kinds(replacedSecond)).toEqual(["new_tab", "files"]);
    expect(replacedSecond.tabs[0]).toBe(twoLaunchers.tabs[0]);
    expect(replacedSecond.activeTabId).toBe(replacedSecond.tabs[1].id);
  });

  it("appends a singleton tab when the active tab is not a new_tab", () => {
    const onFiles = openSingletonTab(createInitialWorkspaceState(), "files");
    const withSubagents = openSingletonTab(onFiles, "subagents");
    expect(kinds(withSubagents)).toEqual(["files", "subagents"]);
    expect(withSubagents.tabs[0]).toBe(onFiles.tabs[0]);
    expect(withSubagents.activeTabId).toBe(withSubagents.tabs[1].id);
  });

  it("activates an existing singleton and drops a redundant active new_tab", () => {
    const filesState = openSingletonTab(createInitialWorkspaceState(), "files");
    const filesId = filesState.tabs[0].id;

    const withLauncher = openNewTab(filesState);
    expect(activeTab(withLauncher).kind).toBe("new_tab");

    const refocused = openSingletonTab(withLauncher, "files");
    expect(refocused.tabs).toHaveLength(1);
    expect(refocused.tabs[0].id).toBe(filesId);
    expect(refocused.activeTabId).toBe(filesId);

    // Active tab is not a launcher: focus the existing singleton without removing anything.
    const withSubagents = openSingletonTab(filesState, "subagents");
    const focusedFiles = openSingletonTab(withSubagents, "files");
    expect(focusedFiles.tabs.map((t) => t.id)).toEqual([
      filesId,
      withSubagents.tabs[1].id,
    ]);
    expect(focusedFiles.activeTabId).toBe(filesId);

    // A file tab exists: the files entry focuses that file tab instead of opening files.
    const withFile = openNewTab(openFileTab(filesState, "docs/README.md"));
    const fileId = withFile.tabs[0].id;
    const focusedFile = openSingletonTab(withFile, "files");
    expect(focusedFile.tabs.map((t) => t.kind)).toEqual(["file"]);
    expect(focusedFile.activeTabId).toBe(fileId);
  });
});

describe("openFileTab", () => {
  it("appends a titled file tab and focuses an already-open path without duplicating", () => {
    const opened = openFileTab(createInitialWorkspaceState(), "docs/README.md");
    expect(kinds(opened)).toEqual(["new_tab", "file"]);
    const readme = opened.tabs[1];
    expect(readme).toMatchObject({
      kind: "file",
      path: "docs/README.md",
      title: "README.md",
    });
    expect(opened.activeTabId).toBe(readme.id);

    const withMain = openFileTab(opened, "src/main.ts");
    expect(withMain.tabs).toHaveLength(3);
    expect(withMain.tabs[2]).toMatchObject({
      kind: "file",
      path: "src/main.ts",
      title: "main.ts",
    });
    expect(withMain.activeTabId).toBe(withMain.tabs[2].id);

    const refocused = openFileTab(withMain, "docs/README.md");
    expect(refocused.tabs).toHaveLength(3);
    expect(
      refocused.tabs.filter((t) => t.kind === "file" && t.path === "docs/README.md"),
    ).toHaveLength(1);
    expect(refocused.tabs[1]).toBe(readme);
    expect(refocused.tabs[2]).toBe(withMain.tabs[2]);
    expect(refocused.activeTabId).toBe(readme.id);
  });
});

describe("activateTab", () => {
  it("switches to an existing tab and ignores unknown or already-active ids", () => {
    const started = openSingletonTab(createInitialWorkspaceState(), "files");
    const state = openFileTab(started, "docs/README.md");
    const filesId = state.tabs[0].id;

    const focused = activateTab(state, filesId);
    expect(focused.activeTabId).toBe(filesId);
    expect(focused.tabs).toBe(state.tabs);

    expect(activateTab(state, "missing-tab")).toBe(state);
    expect(activateTab(focused, filesId)).toBe(focused);
  });
});

describe("closeTab", () => {
  it("activates the right neighbor, else the left neighbor", () => {
    const base = openSingletonTab(createInitialWorkspaceState(), "subagents");
    const withA = openFileTab(base, "a.ts");
    const withB = openFileTab(withA, "b.ts");
    const [baseTab, aTab, bTab] = withB.tabs;

    // Close the active middle tab: right neighbor wins.
    const onA = activateTab(withB, aTab.id);
    const closedMiddle = closeTab(onA, aTab.id);
    expect(closedMiddle.tabs.map((t) => t.id)).toEqual([baseTab.id, bTab.id]);
    expect(closedMiddle.activeTabId).toBe(bTab.id);

    // Close the active rightmost tab: falls back to the left neighbor.
    const closedRightmost = closeTab(withB, bTab.id);
    expect(closedRightmost.tabs.map((t) => t.id)).toEqual([baseTab.id, aTab.id]);
    expect(closedRightmost.activeTabId).toBe(aTab.id);

    // Closing a non-active tab keeps the active tab unchanged.
    const closedBackground = closeTab(withB, baseTab.id);
    expect(closedBackground.tabs.map((t) => t.id)).toEqual([aTab.id, bTab.id]);
    expect(closedBackground.activeTabId).toBe(bTab.id);

    expect(closeTab(withB, "missing-tab")).toBe(withB);
  });

  it("replaces the last remaining tab with a fresh new_tab", () => {
    const filesOnly = openSingletonTab(createInitialWorkspaceState(), "files");
    const afterClose = closeTab(filesOnly, filesOnly.activeTabId);
    expect(afterClose.tabs).toHaveLength(1);
    expect(afterClose.tabs[0].kind).toBe("new_tab");
    expect(afterClose.activeTabId).toBe(afterClose.tabs[0].id);

    const initial = createInitialWorkspaceState();
    const afterClosingLauncher = closeTab(initial, initial.activeTabId);
    expect(afterClosingLauncher.tabs).toHaveLength(1);
    expect(afterClosingLauncher.tabs[0].kind).toBe("new_tab");
    expect(afterClosingLauncher.tabs[0].id).not.toBe(initial.tabs[0].id);
    expect(afterClosingLauncher.activeTabId).toBe(afterClosingLauncher.tabs[0].id);
  });
});

describe("remapFileTabPathsInState", () => {
  it("remaps single file tab and directory descendant file tabs on move", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");
    state = openFileTab(state, "src/nested/b.ts");
    state = openFileTab(state, "src2/c.ts");

    const afterFileMove = remapFileTabPathsInState(state, "src/a.ts", "dst/a.ts");
    expect(
      afterFileMove.tabs.filter((t) => t.kind === "file").map((t) => [t.path, t.title]),
    ).toEqual([
      ["dst/a.ts", "a.ts"],
      ["src/nested/b.ts", "b.ts"],
      ["src2/c.ts", "c.ts"],
    ]);

    const afterDirMove = remapFileTabPathsInState(afterFileMove, "src", "pkg/src");
    expect(
      afterDirMove.tabs.filter((t) => t.kind === "file").map((t) => [t.path, t.title]),
    ).toEqual([
      ["dst/a.ts", "a.ts"],
      ["pkg/src/nested/b.ts", "b.ts"],
      ["src2/c.ts", "c.ts"],
    ]);
  });

  it("preserves tab identity and dirty flag and returns the same state when nothing matches", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");
    const original = state.tabs.find((t) => t.kind === "file")!;
    state = setFileTabDirty(state, original.id, true);

    const remapped = remapFileTabPathsInState(state, "src/a.ts", "dst/a.ts");
    const next = remapped.tabs.find((t) => t.kind === "file")!;
    expect(next.id).toBe(original.id);
    expect(next).toMatchObject({ kind: "file", path: "dst/a.ts", title: "a.ts", dirty: true });

    expect(remapFileTabPathsInState(state, "src", "dst")).not.toBe(state);
    expect(remapFileTabPathsInState(state, "missing.ts", "dst/missing.ts")).toBe(state);
  });

  it("hook action remaps the bucket of the passed threadId regardless of the active thread", () => {
    const { result, rerender } = renderHook(
      ({ threadId }: { threadId: string }) => useWorkspaceTabs(threadId),
      { initialProps: { threadId: "thread-remap-a" } },
    );

    act(() => result.current.openFileTab("src/a.ts"));
    rerender({ threadId: "thread-remap-b" });
    act(() => result.current.openFileTab("src/a.ts"));

    // Calls out to thread-remap-a while thread-remap-b is active must only touch the
    // target bucket.
    act(() => result.current.remapFileTabPaths("thread-remap-a", "src/a.ts", "dst/a.ts"));
    rerender({ threadId: "thread-remap-a" });
    expect(result.current.activeTab).toMatchObject({ kind: "file", path: "dst/a.ts", title: "a.ts" });

    rerender({ threadId: "thread-remap-b" });
    expect(result.current.activeTab).toMatchObject({ kind: "file", path: "src/a.ts", title: "a.ts" });
  });
});

describe("closeFileTabsByPathInState", () => {
  it("closes only the exact file tab and preserves other file tabs", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");
    state = openFileTab(state, "src/b.ts");
    const kept = state.tabs.find((t) => t.kind === "file" && t.path === "src/b.ts")!;

    const next = closeFileTabsByPathInState(state, "src/a.ts", false);
    expect(next.tabs.filter((t) => t.kind === "file").map((t) => t.path)).toEqual(["src/b.ts"]);
    expect(next.tabs.find((t) => t.kind === "file")).toBe(kept);
  });

  it("closes directory descendants by prefix including dirty tabs, but not sibling dirs", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");
    state = openFileTab(state, "src/nested/b.ts");
    state = openFileTab(state, "src2/c.ts");
    const dirtyTab = state.tabs.find((t) => t.kind === "file" && t.path === "src/nested/b.ts")!;
    state = setFileTabDirty(state, dirtyTab.id, true);

    const next = closeFileTabsByPathInState(state, "src", true);
    expect(next.tabs.filter((t) => t.kind === "file").map((t) => t.path)).toEqual(["src2/c.ts"]);
  });

  it("activates the right neighbor, else the left neighbor, when the active tab closes", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");
    state = openFileTab(state, "src/b.ts");
    state = openFileTab(state, "src/c.ts");
    const tabs = state.tabs;
    const middle = tabs.find((t) => t.kind === "file" && t.path === "src/b.ts")!;
    const last = tabs.find((t) => t.kind === "file" && t.path === "src/c.ts")!;
    state = activateTab(state, middle.id);

    const closedMiddle = closeFileTabsByPathInState(state, "src/b.ts", false);
    expect(activeTab(closedMiddle).id).toBe(last.id);

    const closedLast = closeFileTabsByPathInState(closedMiddle, "src/c.ts", false);
    expect(activeTab(closedLast)).toMatchObject({ kind: "file", path: "src/a.ts" });
  });

  it("falls back to a fresh new_tab when all tabs are closed", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");
    state = openFileTab(state, "src/nested/b.ts");
    // Start from a launcher-free state so the directory delete empties the tab bar.
    state = { tabs: state.tabs.filter((t) => t.kind !== "new_tab"), activeTabId: state.activeTabId };

    const next = closeFileTabsByPathInState(state, "src", true);
    expect(kinds(next)).toEqual(["new_tab"]);
    expect(next.activeTabId).toBe(next.tabs[0].id);
  });

  it("returns the same state reference when nothing matches", () => {
    let state = createInitialWorkspaceState();
    state = openFileTab(state, "src/a.ts");

    expect(closeFileTabsByPathInState(state, "src/missing.ts", false)).toBe(state);
    expect(closeFileTabsByPathInState(state, "other", true)).toBe(state);
    // A directory delete must not match a file whose path is a prefix-without-slash.
    expect(closeFileTabsByPathInState(state, "src", true)).not.toBe(state);
    expect(closeFileTabsByPathInState(state, "src/a", true)).toBe(state);
  });

  it("hook action closes matching tabs in the passed threadId bucket only", () => {
    const { result, rerender } = renderHook(
      ({ threadId }: { threadId: string }) => useWorkspaceTabs(threadId),
      { initialProps: { threadId: "thread-del-a" } },
    );

    act(() => result.current.openFileTab("src/a.ts"));
    act(() => result.current.openFileTab("src/b.ts"));
    rerender({ threadId: "thread-del-b" });
    act(() => result.current.openFileTab("src/a.ts"));

    act(() => result.current.closeFileTabsByPath("thread-del-a", "src/a.ts", false));

    rerender({ threadId: "thread-del-a" });
    expect(result.current.tabs.filter((t) => t.kind === "file").map((t) => t.path)).toEqual([
      "src/b.ts",
    ]);

    rerender({ threadId: "thread-del-b" });
    expect(result.current.tabs.filter((t) => t.kind === "file").map((t) => t.path)).toEqual([
      "src/a.ts",
    ]);
  });
});

describe("setFileTabDirty", () => {
  it("marks only the target file tab dirty without mutating other tabs", () => {
    const base = openSingletonTab(createInitialWorkspaceState(), "subagents");
    const withReadme = openFileTab(base, "docs/README.md");
    const state = openFileTab(withReadme, "src/main.ts");
    const readme = state.tabs[1];

    const dirty = setFileTabDirty(state, readme.id, true);
    expect(dirty).not.toBe(state);
    expect(dirty.tabs[1]).not.toBe(readme);
    expect(dirty.tabs[1]).toMatchObject({ kind: "file", path: "docs/README.md", dirty: true });
    expect(dirty.tabs[0]).toBe(state.tabs[0]);
    expect(dirty.tabs[2]).toBe(state.tabs[2]);
    expect(dirty.activeTabId).toBe(state.activeTabId);
    // Original state (and the original tab object) stayed clean.
    expect(readme).not.toHaveProperty("dirty");
    expect(state.tabs[1]).toBe(readme);

    const cleaned = setFileTabDirty(dirty, readme.id, false);
    expect(cleaned.tabs[1]).toMatchObject({ dirty: false });

    // Non-file tabs are unaffected.
    expect(setFileTabDirty(state, state.tabs[0].id, true)).toBe(state);
    expect(setFileTabDirty(state, "missing-tab", true)).toBe(state);
  });
});

describe("useWorkspaceTabs", () => {
  it("keeps a separate tab state per thread across switches", () => {
    const { result, rerender } = renderHook(
      ({ threadId }: { threadId: string | null }) => useWorkspaceTabs(threadId),
      { initialProps: { threadId: "thread-a" as string | null } },
    );

    expect(result.current.tabs.map((t) => t.kind)).toEqual(["new_tab"]);
    const initialTabId = result.current.tabs[0].id;
    expect(result.current.activeTab.id).toBe(initialTabId);

    // Re-rendering before any action keeps the initial tab identity stable.
    rerender({ threadId: "thread-a" });
    expect(result.current.tabs[0].id).toBe(initialTabId);

    act(() => result.current.openNewTab());
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["new_tab", "new_tab"]);
    // The untouched initial launcher keeps its identity; only the new one is fresh.
    expect(result.current.tabs[0].id).toBe(initialTabId);
    const extraTabId = result.current.tabs[1].id;
    expect(extraTabId).not.toBe(initialTabId);

    // Closing the extra launcher falls back to the left neighbor (the initial one).
    act(() => result.current.closeTab(extraTabId));
    expect(result.current.tabs.map((t) => t.id)).toEqual([initialTabId]);
    expect(result.current.activeTab.id).toBe(initialTabId);

    act(() => result.current.openSingletonTab("files"));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["files"]);
    expect(result.current.activeTab.kind).toBe("files");

    rerender({ threadId: "thread-b" });
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["new_tab"]);

    act(() => result.current.openFileTab("src/b.ts"));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["new_tab", "file"]);
    expect(result.current.activeTab).toMatchObject({
      kind: "file",
      path: "src/b.ts",
      title: "b.ts",
    });

    rerender({ threadId: "thread-a" });
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["files"]);
    expect(result.current.activeTab.kind).toBe("files");

    // A null thread gets its own bucket and does not leak into real threads.
    rerender({ threadId: null });
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["new_tab"]);
    act(() => result.current.openSingletonTab("processes"));
    expect(result.current.activeTab.kind).toBe("processes");

    rerender({ threadId: "thread-b" });
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["new_tab", "file"]);

    rerender({ threadId: null });
    expect(result.current.activeTab.kind).toBe("processes");
  });

  it("routes every action to the active thread's state", () => {
    const { result } = renderHook(() => useWorkspaceTabs("thread-actions"));

    act(() => result.current.openSingletonTab("files"));
    const filesId = result.current.tabs[0].id;

    act(() => result.current.openNewTab());
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["files", "new_tab"]);

    act(() => result.current.openFileTab("docs/README.md"));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["files", "new_tab", "file"]);
    const readmeId = result.current.activeTab.id;

    act(() => result.current.setFileTabDirty(readmeId, true));
    expect(result.current.activeTab).toMatchObject({ kind: "file", dirty: true });

    act(() => result.current.activateTab(filesId));
    expect(result.current.activeTab.id).toBe(filesId);

    act(() => result.current.closeTab(readmeId));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["files", "new_tab"]);
    expect(result.current.activeTab.id).toBe(filesId);
  });

  it("removeSingletonTab routes to the active thread and preserves other buckets", () => {
    const { result, rerender } = renderHook(
      ({ threadId }: { threadId: string }) => useWorkspaceTabs(threadId),
      { initialProps: { threadId: "thread-rm-a" } },
    );

    act(() => {
      result.current.openSingletonTab("inference");
      result.current.openSingletonTab("subagents");
    });
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["inference", "subagents"]);
    expect(result.current.activeTab.kind).toBe("subagents");

    rerender({ threadId: "thread-rm-b" });
    act(() => result.current.openSingletonTab("preview"));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["preview"]);

    // Removing on thread A must not touch thread B's bucket.
    rerender({ threadId: "thread-rm-a" });
    act(() => result.current.removeSingletonTab("inference"));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["subagents"]);
    expect(result.current.activeTab.kind).toBe("subagents");

    rerender({ threadId: "thread-rm-b" });
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["preview"]);
    expect(result.current.activeTab.kind).toBe("preview");
  });
});

describe("removeSingletonTab", () => {
  it("returns the same reference when the singleton is absent", () => {
    const state = openSingletonTab(createInitialWorkspaceState(), "subagents");
    expect(removeSingletonTab(state, "preview")).toBe(state);
  });

  it("removes an inactive singleton without changing the active tab", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "inference");
    state = openSingletonTab(state, "subagents");
    // Make inference active, then remove subagents (inactive).
    const inference = state.tabs.find((tab) => tab.kind === "inference")!;
    const activeBefore = activateTab(state, inference.id);
    const next = removeSingletonTab(activeBefore, "subagents");
    expect(next).not.toBe(activeBefore);
    expect(kinds(next)).toEqual(["inference"]);
    expect(next.activeTabId).toBe(inference.id);
    // Input is not mutated.
    expect(activeBefore.tabs).toHaveLength(2);
  });

  it("activates the remaining subagents tab when the active singleton is removed", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "subagents");
    state = openSingletonTab(state, "inference");
    state = openSingletonTab(state, "preview");
    // Active is preview; subagents and inference remain.
    const preview = state.tabs.find((tab) => tab.kind === "preview")!;
    expect(state.activeTabId).toBe(preview.id);
    const next = removeSingletonTab(state, "preview");
    const subagents = next.tabs.find((tab) => tab.kind === "subagents")!;
    expect(kinds(next)).toEqual(["subagents", "inference"]);
    expect(next.activeTabId).toBe(subagents.id);
  });

  it("falls back to the right or left neighbor when no subagents tab remains", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "files");
    state = openSingletonTab(state, "preview");
    const files = state.tabs.find((tab) => tab.kind === "files")!;
    const preview = state.tabs.find((tab) => tab.kind === "preview")!;

    // Active is preview → removing it picks the left neighbor (files).
    const left = removeSingletonTab(state, "preview");
    expect(kinds(left)).toEqual(["files"]);
    expect(left.activeTabId).toBe(files.id);

    // Active is preview, remove the inactive files: active stays preview.
    const inactive = removeSingletonTab(state, "files");
    expect(kinds(inactive)).toEqual(["preview"]);
    expect(inactive.activeTabId).toBe(preview.id);

    // Removing the active files while preview is to its right picks the right neighbor.
    const right = removeSingletonTab(left, "files");
    expect(right.tabs).toHaveLength(1);
    expect(right.tabs[0].kind).toBe("new_tab");
    expect(right.activeTabId).toBe(right.tabs[0].id);

    // Explicit right-neighbor case: [files, preview] with files active.
    const withFilesActive = activateTab(state, files.id);
    const rightNeighbor = removeSingletonTab(withFilesActive, "files");
    expect(kinds(rightNeighbor)).toEqual(["preview"]);
    expect(rightNeighbor.activeTabId).toBe(preview.id);
  });

  it("replaces the last remaining singleton with a fresh new_tab", () => {
    const state = openSingletonTab(createInitialWorkspaceState(), "preview");
    const next = removeSingletonTab(state, "preview");
    expect(next.tabs).toHaveLength(1);
    expect(next.tabs[0].kind).toBe("new_tab");
    expect(next.tabs[0].id).not.toBe(state.tabs[0].id);
    expect(next.activeTabId).toBe(next.tabs[0].id);
  });
});

describe("removeSingletonTabEverywhere", () => {
  it("cleans matching singletons in every bucket and preserves unrelated ones", () => {
    // a: inference 激活 + subagents 在旁 → 移除后落在 subagents
    const a = openSingletonTab(
      openSingletonTab(createInitialWorkspaceState(), "inference"),
      "subagents",
    );
    const aActive = activateTab(a, a.tabs.find((t) => t.kind === "inference")!.id);
    // b: inference 在旁（非激活）+ files 激活 → 移除后仍停在文件标签
    const bWithInference = openSingletonTab(createInitialWorkspaceState(), "inference");
    const b = openFileTab(bWithInference, "docs/a.md");
    // c: 只有 preview → 不受影响，保持同一引用
    const c = openSingletonTab(createInitialWorkspaceState(), "preview");

    const states = new Map<string, ThreadWorkspaceState>([
      ["a", aActive],
      ["b", b],
      ["c", c],
    ]);
    const next = removeSingletonTabEverywhere(states, "inference");
    expect(next).not.toBe(states);

    const aAfter = next.get("a")!;
    expect(kinds(aAfter)).toEqual(["subagents"]);
    expect(aAfter.activeTabId).toBe(aAfter.tabs[0].id);
    expect(activeTab(aAfter).kind).toBe("subagents");

    const bAfter = next.get("b")!;
    expect(kinds(bAfter)).toEqual(["file"]);
    expect(activeTab(bAfter).kind).toBe("file");

    expect(next.get("c")).toBe(c);
    // 入参没被改动。
    expect(kinds(states.get("a")!)).toEqual(["inference", "subagents"]);
  });

  it("lands the active-feature bucket on subagents even when it had only that tab", () => {
    const only = openSingletonTab(createInitialWorkspaceState(), "preview");
    const states = new Map<string, ThreadWorkspaceState>([["only", only]]);
    const next = removeSingletonTabEverywhere(states, "preview");
    const after = next.get("only")!;
    expect(kinds(after)).toEqual(["subagents"]);
    expect(activeTab(after).kind).toBe("subagents");
  });

  it("keeps the inactive-feature bucket's active tab", () => {
    const withPreview = openSingletonTab(createInitialWorkspaceState(), "preview");
    // [preview, file]，活跃的是 file；preview 非激活。
    const active = openFileTab(withPreview, "src/main.ts");
    const states = new Map<string, ThreadWorkspaceState>([["t", active]]);
    const next = removeSingletonTabEverywhere(states, "preview");
    const after = next.get("t")!;
    expect(kinds(after)).toEqual(["file"]);
    expect(activeTab(after)).toMatchObject({ kind: "file", path: "src/main.ts" });
  });

  it("returns the same map reference when nothing changes", () => {
    const a = openSingletonTab(createInitialWorkspaceState(), "files");
    const b = openSingletonTab(openSingletonTab(createInitialWorkspaceState(), "preview"), "processes");
    const states = new Map<string, ThreadWorkspaceState>([
      ["a", a],
      ["b", b],
    ]);
    const next = removeSingletonTabEverywhere(states, "inference");
    expect(next).toBe(states);
    expect(next.get("a")).toBe(a);
    expect(next.get("b")).toBe(b);

    const empty = new Map<string, ThreadWorkspaceState>();
    expect(removeSingletonTabEverywhere(empty, "preview")).toBe(empty);
  });

  it("hook action cleans every thread bucket and leaves other tabs intact", () => {
    const { result, rerender } = renderHook(
      ({ threadId }: { threadId: string }) => useWorkspaceTabs(threadId),
      { initialProps: { threadId: "thread-all-a" } },
    );

    // thread-all-a: inference 激活 + subagents
    act(() => {
      result.current.openSingletonTab("inference");
      result.current.openSingletonTab("subagents");
    });
    act(() => {
      const inference = result.current.tabs.find((t) => t.kind === "inference")!;
      result.current.activateTab(inference.id);
    });
    expect(result.current.activeTab.kind).toBe("inference");

    // thread-all-b: files 激活 + inference（非激活），另开占位单例
    rerender({ threadId: "thread-all-b" });
    act(() => result.current.openSingletonTab("files"));
    act(() => result.current.openSingletonTab("inference"));
    act(() => {
      const files = result.current.tabs.find((t) => t.kind === "files")!;
      result.current.activateTab(files.id);
    });
    expect(result.current.activeTab.kind).toBe("files");

    // 从任意线程调用：所有桶里的 inference 都要清掉
    rerender({ threadId: "thread-all-a" });
    act(() => result.current.removeSingletonTabEverywhere("inference"));

    // 当前线程绝不会再残留 inference；若是激活标签则落在 subagents 上
    expect(result.current.tabs.some((t) => t.kind === "inference")).toBe(false);
    expect(result.current.activeTab.kind).toBe("subagents");
    expect(result.current.tabs.some((t) => t.kind === "files")).toBe(false);

    rerender({ threadId: "thread-all-b" });
    expect(result.current.tabs.some((t) => t.kind === "inference")).toBe(false);
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["files"]);
    expect(result.current.activeTab.kind).toBe("files");
  });
});

describe("side_chat singleton tab", () => {
  it("opens, reuses, and removes side_chat across thread buckets", () => {
    const initial = createInitialWorkspaceState();
    const opened = openSingletonTab(initial, "side_chat");
    expect(opened.tabs).toHaveLength(1);
    expect(opened.tabs[0]?.kind).toBe("side_chat");
    expect(opened.activeTabId).toBe(opened.tabs[0]?.id);

    const reused = openSingletonTab(opened, "side_chat");
    expect(reused).toBe(opened);

    const buckets = new Map<string, ThreadWorkspaceState>([
      ["t1", opened],
      ["t2", openSingletonTab(openSingletonTab(createInitialWorkspaceState(), "files"), "side_chat")],
    ]);
    const cleaned = removeSingletonTabEverywhere(buckets, "side_chat");
    expect(cleaned.get("t1")?.tabs.some((t) => t.kind === "side_chat")).toBe(false);
    expect(cleaned.get("t2")?.tabs.some((t) => t.kind === "side_chat")).toBe(false);
  });
});

describe("preview and pin file tabs", () => {
  it("replaces active files tab in place on first file open", () => {
    const withFiles = openSingletonTab(createInitialWorkspaceState(), "files");
    const opened = openFileTab(withFiles, "src/a.ts", { preview: true });
    expect(opened.tabs).toHaveLength(1);
    expect(opened.tabs[0]).toMatchObject({
      kind: "file",
      path: "src/a.ts",
      title: "a.ts",
      preview: true,
    });
    expect(opened.activeTabId).toBe(opened.tabs[0].id);
  });

  it("reuses a clean preview tab in place with a fresh id", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "subagents");
    state = openFileTab(state, "src/a.ts", { preview: true });
    const firstPreviewId = state.activeTabId;
    state = openFileTab(state, "src/b.ts", { preview: false });
    state = openFileTab(state, "src/c.ts", { preview: true });

    expect(state.tabs.map((t) => (t.kind === "file" ? t.path : t.kind))).toEqual([
      "subagents",
      "src/c.ts",
      "src/b.ts",
    ]);
    const replaced = state.tabs[1];
    expect(replaced.kind === "file" && replaced.preview).toBe(true);
    expect(replaced.id).not.toBe(firstPreviewId);
    expect(state.activeTabId).toBe(replaced.id);
  });

  it("upgrades preview tab on double-click open and does not downgrade pinned tab", () => {
    let state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: true });
    const tabId = state.activeTabId;
    state = openFileTab(state, "src/a.ts", { preview: false });
    expect(state.activeTabId).toBe(tabId);
    expect(state.tabs.find((t) => t.id === tabId)).toMatchObject({ preview: false });

    const afterSingleClick = openFileTab(state, "src/a.ts", { preview: true });
    expect(afterSingleClick).toBe(state);
  });

  it("pins a preview tab via pinFileTab and automatically on dirty", () => {
    let state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: true });
    const previewId = state.activeTabId;
    const pinned = pinFileTab(state, previewId);
    expect(pinned.tabs.find((t) => t.id === previewId)).toMatchObject({ preview: false });
    expect(pinFileTab(pinned, previewId)).toBe(pinned);

    const dirtyState = setFileTabDirty(state, previewId, true);
    expect(dirtyState.tabs.find((t) => t.id === previewId)).toMatchObject({
      dirty: true,
      preview: false,
    });
    const nextPreview = openFileTab(dirtyState, "src/b.ts", { preview: true });
    expect(nextPreview.tabs.filter((t) => t.kind === "file")).toHaveLength(2);
  });

  it("pinFileTab is a no-op for unknown and non-file tabs", () => {
    const withSingleton = openSingletonTab(createInitialWorkspaceState(), "files");
    expect(pinFileTab(withSingleton, withSingleton.activeTabId)).toBe(withSingleton);
    expect(pinFileTab(withSingleton, "missing-tab")).toBe(withSingleton);
  });

  it("focuses existing file tab when opening files singleton from launcher", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "files");
    state = openFileTab(state, "src/a.ts", { preview: false });
    const fileId = state.activeTabId;
    state = openNewTab(state);
    const next = openSingletonTab(state, "files");
    expect(next.tabs.some((t) => t.kind === "files")).toBe(false);
    expect(next.tabs.some((t) => t.kind === "new_tab")).toBe(false);
    expect(next.activeTabId).toBe(fileId);
  });

  it("openSingletonTab files activates the last file tab when no file tab is active", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "files");
    state = openFileTab(state, "src/a.ts", { preview: false });
    state = openFileTab(state, "src/b.ts", { preview: false });
    const lastFileId = state.activeTabId;
    state = openNewTab(state);
    const next = openSingletonTab(state, "files");
    expect(next.tabs.some((t) => t.kind === "files")).toBe(false);
    expect(next.tabs.some((t) => t.kind === "new_tab")).toBe(false);
    expect(next.activeTabId).toBe(lastFileId);
  });

  it("preserves preview flag during remapFileTabPathsInState", () => {
    const state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: true });
    const remapped = remapFileTabPathsInState(state, "src/a.ts", "lib/a.ts");
    const fileTab = remapped.tabs.find((t) => t.kind === "file");
    expect(fileTab).toMatchObject({ path: "lib/a.ts", title: "a.ts", preview: true });
  });

  it("exposes preview open and pin through the hook actions", () => {
    const { result } = renderHook(() => useWorkspaceTabs("thread-preview-actions"));

    act(() => result.current.openSingletonTab("files"));
    act(() => result.current.openFileTab("src/a.ts", { preview: true }));
    expect(result.current.tabs.map((t) => t.kind)).toEqual(["file"]);
    expect(result.current.activeTab).toMatchObject({ kind: "file", preview: true });
    const previewId = result.current.activeTab.id;

    act(() => result.current.pinFileTab(previewId));
    expect(result.current.activeTab).toMatchObject({ kind: "file", preview: false });

    act(() => result.current.openFileTab("src/b.ts", { preview: true }));
    expect(result.current.tabs.filter((t) => t.kind === "file")).toHaveLength(2);
    expect(result.current.activeTab).toMatchObject({ kind: "file", path: "src/b.ts", preview: true });
  });
});

describe("file tab refresh and line jump", () => {
  it("increments reloadNonce and sets jumpLine when opening an already-open file tab", () => {
    let state = openFileTab(createInitialWorkspaceState(), "docs/spec.md", { preview: false });
    const first = state.tabs.find((tab) => tab.kind === "file");
    if (!first || first.kind !== "file") throw new Error("expected file tab");
    expect(first.reloadNonce).toBeUndefined();
    expect(first.jumpLine).toBeUndefined();

    state = openFileTab(state, "docs/spec.md", { refreshIfOpen: true, line: 12 });
    const second = state.tabs.find((tab) => tab.id === first.id);
    expect(second).toMatchObject({ kind: "file", reloadNonce: 1 });
    if (!second || second.kind !== "file") throw new Error("expected file tab");
    expect(second.jumpLine?.line).toBe(12);

    state = openFileTab(state, "docs/spec.md", { refreshIfOpen: true, line: 12 });
    const third = state.tabs.find((tab) => tab.id === first.id);
    if (!third || third.kind !== "file") throw new Error("expected file tab");
    expect(third.reloadNonce).toBe(2);
    expect(third.jumpLine?.nonce).not.toBe(second.jumpLine?.nonce);
  });

  it("attaches jumpLine when a new file tab is opened with a line", () => {
    const state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { line: 7 });
    const tab = state.tabs.find((candidate) => candidate.id === state.activeTabId);
    if (!tab || tab.kind !== "file") throw new Error("expected file tab");
    expect(tab.jumpLine?.line).toBe(7);
    expect(typeof tab.jumpLine?.nonce).toBe("number");
  });

  it("refreshActiveFileTab bumps reloadNonce only when the active tab is a file tab", () => {
    const initial = createInitialWorkspaceState();
    expect(refreshActiveFileTab(initial)).toBe(initial);

    let state = openFileTab(createInitialWorkspaceState(), "docs/spec.md", { preview: false });
    const fileId = state.activeTabId;
    state = refreshActiveFileTab(state);
    expect(state.tabs.find((tab) => tab.id === fileId)).toMatchObject({ reloadNonce: 1 });
    state = refreshActiveFileTab(state);
    expect(state.tabs.find((tab) => tab.id === fileId)).toMatchObject({ reloadNonce: 2 });

    const singleton = openSingletonTab(createInitialWorkspaceState(), "subagents");
    expect(refreshActiveFileTab(singleton)).toBe(singleton);
  });

  it("exposes refreshActiveFileTab and jump options through the hook", () => {
    const { result } = renderHook(() => useWorkspaceTabs("thread-refresh-actions"));
    act(() => result.current.openFileTab("docs/spec.md", { preview: false }));
    act(() => result.current.openFileTab("docs/spec.md", { refreshIfOpen: true, line: 5 }));
    expect(result.current.activeTab).toMatchObject({
      kind: "file",
      reloadNonce: 1,
      jumpLine: { line: 5 },
    });
    act(() => result.current.refreshActiveFileTab());
    expect(result.current.activeTab).toMatchObject({ kind: "file", reloadNonce: 2 });
  });
});
