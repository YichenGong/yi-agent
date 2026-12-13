/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, renderHook } from "@testing-library/react";
import {
  WorkspaceActionsProvider,
  useOptionalWorkspaceActions,
  useWorkspaceActions,
  type WorkspaceActions,
} from "./WorkspaceActionsContext";

afterEach(() => {
  cleanup();
});

/**
 * A complete action table, every member a distinct `vi.fn()`.
 *
 * Written out rather than spread from a helper so a member going missing from
 * the interface is a compile error here, not a silently untested surface.
 * Optional capability members are spelled out on purpose: `App` supplies every
 * one of them, so this is the production-shaped table.
 */
function makeActions(): WorkspaceActions {
  return {
    onSelect: vi.fn(),
    onRename: vi.fn(),
    onDelete: vi.fn(),
    onFork: vi.fn(),
    onTogglePin: vi.fn(),
    onReorderPinned: vi.fn(),
    onSetTag: vi.fn(),
    onSetLeadAvatar: vi.fn(),
    onBatchDelete: vi.fn(),
    onBatchTogglePin: vi.fn(),
    onBatchSetTag: vi.fn(),
    onBatchFork: vi.fn(),
    onCreateGroup: vi.fn(),
    onUpdateGroup: vi.fn(),
    onSetGroupMembers: vi.fn(),
    onDeleteGroup: vi.fn(),
    onError: vi.fn(),
    onNew: vi.fn(),
    onRemoveWorkspace: vi.fn(),
    onBrowse: vi.fn(),
    onOpenKanban: vi.fn(),
    onAddKanban: vi.fn(),
    onRemoveKanban: vi.fn(),
    onOpenSettings: vi.fn(),
    onLinkFolder: vi.fn(),
    onUnlinkFolder: vi.fn(),
  };
}

/**
 * The minimal table a host may supply: only the non-capability actions.
 *
 * This is the shape that makes the `?` on the capability members meaningful —
 * a sidebar reading it must hide those entries instead of rendering dead
 * buttons. Compiling this function is itself the assertion that the required
 * members alone are a valid `WorkspaceActions`.
 */
function makeRequiredOnlyActions(): WorkspaceActions {
  return {
    onSelect: vi.fn(),
    onRename: vi.fn(),
    onDelete: vi.fn(),
    onFork: vi.fn(),
    onTogglePin: vi.fn(),
    onReorderPinned: vi.fn(),
    onSetTag: vi.fn(),
    onCreateGroup: vi.fn(),
    onUpdateGroup: vi.fn(),
    onSetGroupMembers: vi.fn(),
    onDeleteGroup: vi.fn(),
    onError: vi.fn(),
    onNew: vi.fn(),
    onRemoveWorkspace: vi.fn(),
    onBrowse: vi.fn(),
    onOpenSettings: vi.fn(),
    onLinkFolder: vi.fn(),
    onUnlinkFolder: vi.fn(),
  };
}

describe("WorkspaceActionsContext", () => {
  it("useOptionalWorkspaceActions returns null with no provider", () => {
    const { result } = renderHook(() => useOptionalWorkspaceActions());
    expect(result.current).toBeNull();
  });

  it("useWorkspaceActions throws a clear error with no provider", () => {
    // React logs the render error itself; keep the suite output pristine.
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(() => renderHook(() => useWorkspaceActions())).toThrow(
        /WorkspaceActionsProvider/,
      );
    } finally {
      spy.mockRestore();
    }
  });

  it("passes the full action table through by reference", () => {
    const actions = makeActions();
    const { result } = renderHook(() => useWorkspaceActions(), {
      wrapper: ({ children }) => (
        <WorkspaceActionsProvider value={actions}>{children}</WorkspaceActionsProvider>
      ),
    });

    // Identity, not deep equality: the context must not clone or rebuild the
    // table, or every consumer would re-render on each provider render.
    expect(result.current).toBe(actions);
    expect(result.current.onSelect).toBe(actions.onSelect);
    expect(result.current.onDeleteGroup).toBe(actions.onDeleteGroup);
    expect(result.current.onUnlinkFolder).toBe(actions.onUnlinkFolder);
  });

  it("useOptionalWorkspaceActions resolves the provided table", () => {
    const actions = makeActions();
    const { result } = renderHook(() => useOptionalWorkspaceActions(), {
      wrapper: ({ children }) => (
        <WorkspaceActionsProvider value={actions}>{children}</WorkspaceActionsProvider>
      ),
    });
    expect(result.current).toBe(actions);
  });

  it("omitted capability members resolve to undefined (hide-the-entry contract)", () => {
    // Task 12 wires `prop ?? actions?.onX` and renders an entry only when the
    // resulting callback exists. A provider that omits a capability must
    // therefore surface `undefined`, not a throwing or fallback function.
    const actions = makeRequiredOnlyActions();
    const { result } = renderHook(() => useOptionalWorkspaceActions(), {
      wrapper: ({ children }) => (
        <WorkspaceActionsProvider value={actions}>{children}</WorkspaceActionsProvider>
      ),
    });

    const supplied = result.current;
    expect(supplied).toBe(actions);
    expect(supplied?.onSetLeadAvatar).toBeUndefined();
    expect(supplied?.onBatchDelete).toBeUndefined();
    expect(supplied?.onBatchTogglePin).toBeUndefined();
    expect(supplied?.onBatchSetTag).toBeUndefined();
    expect(supplied?.onBatchFork).toBeUndefined();
    expect(supplied?.onOpenKanban).toBeUndefined();
    expect(supplied?.onAddKanban).toBeUndefined();
    expect(supplied?.onRemoveKanban).toBeUndefined();
    // Required members are unaffected: the gate is per-capability, not global.
    expect(supplied?.onSelect).toBe(actions.onSelect);
  });
});
