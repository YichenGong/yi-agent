/**
 * Shared helpers for the browser screenshot fixtures.
 *
 * Every fixture mounts real components against `src/index.css` with no sidecar
 * behind them: `fakeCall` stands in for the RPC channel, and
 * `staticWorkspaceTabs` hands `ThreadDetailPanel` a fixed tab set for fixtures
 * whose check scripts only read DOM (no tab interaction needed). Fixtures that
 * need genuine tab behaviour build their own state from the pure reducers in
 * `src/hooks/useWorkspaceTabs.ts` instead (see `workspace.tsx`).
 */
import type { RpcCall } from "../../src/lib/rpcCall";
import {
  createInitialWorkspaceState,
  openSingletonTab,
  type SingletonTabKind,
  type UseWorkspaceTabsResult,
} from "../../src/hooks/useWorkspaceTabs";

/** A fixture has no backend: any unexpected RPC rejects loudly. */
export const fakeCall: RpcCall = () => Promise.reject(new Error("no rpc in fixture"));

/** Static tab set for fixtures whose check scripts only read DOM (no interaction needed). */
export function staticWorkspaceTabs(
  kinds: SingletonTabKind[],
  active: SingletonTabKind,
): UseWorkspaceTabsResult {
  let state = kinds.reduce((acc, kind) => openSingletonTab(acc, kind), createInitialWorkspaceState());
  state = openSingletonTab(state, active);
  const activeTab = state.tabs.find((tab) => tab.id === state.activeTabId)!;
  return {
    tabs: state.tabs,
    activeTab,
    openNewTab: () => {},
    openSingletonTab: () => {},
    openFileTab: () => {},
    activateTab: () => {},
    closeTab: () => {},
    setFileTabDirty: () => {},
    removeSingletonTab: () => {},
    removeSingletonTabEverywhere: () => {},
  };
}
