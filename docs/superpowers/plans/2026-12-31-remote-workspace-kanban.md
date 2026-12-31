# Remote Workspace Kanban Support Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable full kanban board support for remote SSH server workspaces in the desktop frontend—including sidebar add/open/remove entrypoints, slot-isolated board state and RPC routing, remote server header badge, cross-slot card thread navigation, and multi-server switching in Settings -> Kanban.

**Architecture:** Promote kanban identity from a single path string (`string | null`) to an explicit slot-bound target (`KanbanTarget = { slot: Slot; project: string }`) and bucket installed kanban paths by slot (`Record<Slot, string[]>`). Route all `kanban/*` RPCs directly through `registry.get(slot)` rather than the floating global `clientRef`, and reuse `SettingsModelsTab`'s target-server selector pattern in `SettingsKanbanTab`.

**Tech Stack:** TypeScript, React, Tailwind CSS, Vitest, Testing Library (`desktop/`). No Rust backend changes required (remote `yi-agent-app-server` already implements all `kanban/*` RPCs).

## Global Constraints

- Do NOT modify any Rust backend files under `yi-agent-rs/`; all changes live in `desktop/` (and `docs/project-management/` in the final task).
- Preserve backward compatibility for existing local-only callers and unit tests: omitting `slot` in callbacks defaults to `LOCAL_SLOT`, omitting `kanbanAddedBySlot` / `activeKanban` falls back to `kanbanAdded` / `activeKanbanProject`, and `SettingsKanbanTab` renders zero server-selector UI when `remoteEnabled` is false or `remoteServers` is empty.
- All new i18n keys must be added to both `desktop/src/lib/i18n/messages/zh/settings.ts` and `desktop/src/lib/i18n/messages/en/settings.ts` with identical key sets (`i18n.test.tsx` enforces parity).
- Never use emoji in UI copy, comments, or commit messages.
- Verification commands run inside `desktop/`: `npx tsc --noEmit` and `npm test` (plus targeted `npx vitest run <file>` per task).

---

### Task 1: `KanbanTarget` Type & Remote Server Badge in `KanbanHeader` / `ProjectKanban`

**Files:**
- Create: `desktop/src/lib/kanbanTarget.ts`
- Modify: `desktop/src/components/KanbanHeader.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Test: `desktop/src/components/KanbanHeader.test.tsx`
- Test: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Produces (`desktop/src/lib/kanbanTarget.ts`):
  - `export interface KanbanTarget { slot: Slot; project: string; }`
  - `export function isSameKanbanTarget(a: KanbanTarget | null, b: KanbanTarget | null): boolean`
- Produces (`KanbanHeaderProps` & `ProjectKanban` props):
  - Optional `serverLabel?: string | null` prop; when non-empty, renders `<span data-kanban-server-badge="">{serverLabel}</span>` between the project title `<h2>` and the card count badge.

- [ ] **Step 1: Write failing tests for `serverLabel` badge in `KanbanHeader.test.tsx` and `ProjectKanban.test.tsx`**

In `desktop/src/components/KanbanHeader.test.tsx`, add a test verifying that passing `serverLabel="构建机"` renders `[data-kanban-server-badge]` with text `"构建机"`, and omitting `serverLabel` renders no `[data-kanban-server-badge]`:

```tsx
it("renders a server badge when serverLabel is provided and hides it for local boards", () => {
  const { rerender } = render(
    <KanbanHeader
      project="/srv/app"
      totalCount={3}
      filteredCount={3}
      attentionCount={0}
      isReadyBoard={true}
      isMobile={false}
      syncNotice={null}
      searchQuery=""
      onSearchQueryChange={() => {}}
      onlyAttention={false}
      onToggleOnlyAttention={() => {}}
      onRefresh={() => {}}
    />,
  );
  expect(document.querySelector("[data-kanban-server-badge]")).toBeNull();

  rerender(
    <KanbanHeader
      project="/srv/app"
      serverLabel="构建机"
      totalCount={3}
      filteredCount={3}
      attentionCount={0}
      isReadyBoard={true}
      isMobile={false}
      syncNotice={null}
      searchQuery=""
      onSearchQueryChange={() => {}}
      onlyAttention={false}
      onToggleOnlyAttention={() => {}}
      onRefresh={() => {}}
    />,
  );
  const badge = document.querySelector("[data-kanban-server-badge]");
  expect(badge).not.toBeNull();
  expect(badge?.textContent).toBe("构建机");
});
```

In `desktop/src/components/ProjectKanban.test.tsx`, add a test passing `serverLabel="gpu-box"` to `<ProjectKanban>` and asserting `[data-kanban-server-badge]` displays `"gpu-box"`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/KanbanHeader.test.tsx src/components/ProjectKanban.test.tsx`
Expected: FAIL because `serverLabel` is not accepted or rendered yet.

- [ ] **Step 3: Create `desktop/src/lib/kanbanTarget.ts` and implement `serverLabel` in `KanbanHeader.tsx` and `ProjectKanban.tsx`**

Create `desktop/src/lib/kanbanTarget.ts`:

```ts
import type { Slot } from "./slots";

/**
 * 显式槽位绑定的看板目标：同一路径可能同时存在于本机与多台远端服务器上，
 * 用 `{ slot, project }` 作为唯一标识避免跨机器串台。
 */
export interface KanbanTarget {
  slot: Slot;
  project: string;
}

export function isSameKanbanTarget(
  a: KanbanTarget | null,
  b: KanbanTarget | null,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.slot === b.slot && a.project === b.project;
}
```

In `desktop/src/components/KanbanHeader.tsx`:
- Add `serverLabel?: string | null;` to `KanbanHeaderProps` and destructure it in `KanbanHeader`.
- In `identity`, right after the `<h2>` element:

```tsx
      {serverLabel ? (
        <span
          data-kanban-server-badge=""
          className="max-w-[110px] shrink-0 truncate rounded bg-raised px-1.5 py-0.5 text-[10px] font-normal text-fg-subtle"
        >
          {serverLabel}
        </span>
      ) : null}
```

In `desktop/src/components/ProjectKanban.tsx`:
- Add `serverLabel?: string | null;` to `ProjectKanban` props and forward `serverLabel={serverLabel}` to `<KanbanHeader />`.

- [ ] **Step 4: Run tests and typecheck**

Run: `cd desktop && npx vitest run src/components/KanbanHeader.test.tsx src/components/ProjectKanban.test.tsx && npx tsc --noEmit`
Expected: PASS and 0 TypeScript errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanTarget.ts desktop/src/components/KanbanHeader.tsx desktop/src/components/ProjectKanban.tsx desktop/src/components/KanbanHeader.test.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): add KanbanTarget type and serverLabel badge on KanbanHeader"
```

---

### Task 2: Remote Workspace Kanban Menu & Persistent Row in `ThreadSidebar`

**Files:**
- Modify: `desktop/src/contexts/WorkspaceActionsContext.tsx`
- Modify: `desktop/src/hooks/useWorkspaceActions.ts`
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Test: `desktop/src/components/ThreadSidebar.remote.test.tsx`

**Interfaces:**
- Consumes: `KanbanTarget` from `desktop/src/lib/kanbanTarget.ts`, `LOCAL_SLOT` / `Slot` from `desktop/src/lib/slots.ts`.
- Produces (`WorkspaceActions` & `ThreadSidebarProps`):
  - `onOpenKanban?: (cwd: string, slot?: Slot) => void`
  - `onAddKanban?: (cwd: string, slot?: Slot) => void`
  - `onRemoveKanban?: (cwd: string, slot?: Slot) => void`
  - `kanbanAddedBySlot?: Record<Slot, string[]>` (local fallback: `kanbanAdded ?? []`)
  - `activeKanban?: KanbanTarget | null` (fallback: `activeKanbanProject ? { slot: LOCAL_SLOT, project: activeKanbanProject } : null`)
  - `UseWorkspaceActionsDeps`:
    - `setKanbanTarget?: (target: KanbanTarget | null) => void` (or update `setKanbanProject` to `setKanbanTarget: (target: KanbanTarget | null) => void` — keep `useWorkspaceActions.ts` and `App.tsx` aligned; in Task 2 update `useWorkspaceActions` to accept `setKanbanTarget: (target: KanbanTarget | null) => void` or support `(cwd: string, slot?: Slot)` cleanly; see Step 3 below so `App.tsx` stays compiling at every commit!)

- [ ] **Step 1: Write failing tests in `desktop/src/components/ThreadSidebar.remote.test.tsx`**

Add tests in `desktop/src/components/ThreadSidebar.remote.test.tsx` covering:
1. Disconnected remote workspace context menu does NOT render kanban menu items (`[data-remote-menu-add-kanban]`, `[data-remote-menu-open-kanban]`, `[data-remote-menu-remove-kanban]`), and missing (`exists: false`) connected remote workspace does NOT render them either.
2. Connected existing remote workspace without kanban installed renders `[data-remote-menu-add-kanban]`; clicking it invokes `onAddKanban(ws.path, ws.slot)`.
3. Connected existing remote workspace with `kanbanAddedBySlot={{ [ws.slot]: [ws.path] }}`:
   - Context menu renders `[data-remote-menu-open-kanban]` and `[data-remote-menu-remove-kanban]`; clicking invokes `onOpenKanban(ws.path, ws.slot)` and `onRemoveKanban(ws.path, ws.slot)`.
   - When expanded, renders `[data-kanban-row="remote:<serverId>:<path>"]` above threads; clicking invokes `onOpenKanban(ws.path, ws.slot)`.
4. Same path (`/srv/app`) in both local workspace and remote workspace: when `activeKanban={{ slot: "gpu-1", project: "/srv/app" }}`, only the remote kanban row has `aria-current="page"` and the local row does NOT.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.remote.test.tsx`
Expected: FAIL on the new remote kanban assertions.

- [ ] **Step 3: Implement multi-slot kanban support in `WorkspaceActionsContext.tsx`, `useWorkspaceActions.ts`, and `ThreadSidebar.tsx`**

1. In `desktop/src/contexts/WorkspaceActionsContext.tsx`:
   Update the 3 callback signatures:
   ```ts
   onOpenKanban?: (cwd: string, slot?: Slot) => void;
   onAddKanban?: (cwd: string, slot?: Slot) => void;
   onRemoveKanban?: (cwd: string, slot?: Slot) => void;
   ```

2. In `desktop/src/hooks/useWorkspaceActions.ts`:
   Update `addKanban`, `removeKanban`, and `onOpenKanban` to accept optional `slot?: Slot` (defaulting to `LOCAL_SLOT` when forwarding to `setKanbanProject` / `setKanbanTarget`):
   - Keep `setKanbanProject` accepting `(cwd: string | null, slot?: Slot) => void` (or update in Task 4 to `setKanbanTarget`, while keeping Task 2 compiling cleanly with `App.tsx`!). Using `(cwd: string | null, slot?: Slot) => void` in Task 2 keeps `App.tsx` 100% green between commits, and Task 4 wires `slot` end-to-end.
   - Forward `(cwd, slot) => implRef.current.onOpenKanban?.(cwd, slot)`, `(cwd, slot) => implRef.current.onAddKanban?.(cwd, slot)`, `(cwd, slot) => implRef.current.onRemoveKanban?.(cwd, slot)`.

3. In `desktop/src/components/ThreadSidebar.tsx`:
   - Add optional props:
     ```ts
     kanbanAddedBySlot?: Record<Slot, string[]>;
     activeKanban?: KanbanTarget | null;
     ```
   - Update prop types `onOpenKanban`, `onAddKanban`, `onRemoveKanban` to `(cwd: string, slot?: Slot) => void`.
   - Derive local values:
     ```ts
     const localKanbanAdded = kanbanAddedBySlot?.[LOCAL_SLOT] ?? kanbanAdded;
     const resolvedActiveKanban: KanbanTarget | null =
       activeKanban !== undefined
         ? activeKanban
         : activeKanbanProject
           ? { slot: LOCAL_SLOT, project: activeKanbanProject }
           : null;
     ```
   - In the local workspace renderer:
     - Check `localKanbanAdded.includes(g.workspace)` instead of `kanbanAdded.includes(g.workspace)`.
     - Check active highlight with `resolvedActiveKanban?.slot === LOCAL_SLOT && resolvedActiveKanban.project === g.workspace`.
     - Pass `LOCAL_SLOT` on local menu/row clicks: `onOpenKanban?.(g.workspace, LOCAL_SLOT)` (or omit when local, wait — check existing `ThreadSidebar.test.tsx`! Existing tests may assert `expect(onOpenKanban).toHaveBeenCalledWith("/proj")` with 1 argument! So for local rows, keep calling `onOpenKanban?.(g.workspace)` / `onAddKanban?.(g.workspace)` / `onRemoveKanban?.(g.workspace)` with 1 argument, and for remote rows call with 2 arguments `(ws.path, ws.slot)`! That matches how `onNewWithSlot` already works on line 655 of `ThreadSidebar.tsx`!).
   - In `renderRemoteWorkspaceNode(ws)`:
     - Compute `const remoteKanbanAdded = (kanbanAddedBySlot?.[ws.slot] ?? []).includes(ws.path);`
     - Compute `const isRemoteKanbanActive = resolvedActiveKanban?.slot === ws.slot && resolvedActiveKanban.project === ws.path;`
     - In `[data-remote-menu]`, when `isConnected && ws.exists`:
       - If `remoteKanbanAdded`: render `[data-remote-menu-open-kanban]` (`t("sidebar.openKanban")`) calling `onOpenKanban?.(ws.path, ws.slot)`, and if `onRemoveKanban` is present, render `[data-remote-menu-remove-kanban]` (`t("sidebar.removeKanban")`) calling `onRemoveKanban(ws.path, ws.slot)`.
       - Else if `onAddKanban`: render `[data-remote-menu-add-kanban]` (`t("sidebar.addKanban")`) calling `onAddKanban(ws.path, ws.slot)`.
     - Below the `<Popover>` and above the `threads.map(...)`, when `!isCollapsed && isConnected && remoteKanbanAdded`:
       - Render the persistent kanban row button matching the local kanban row styling, with `data-kanban-row={ws.key}`, `aria-label={t("sidebar.openKanbanAria", { name: basename(ws.path) })}`, `aria-current={isRemoteKanbanActive ? "page" : undefined}`, and `onClick={() => onOpenKanban?.(ws.path, ws.slot)}`.

- [ ] **Step 4: Run sidebar tests and typecheck**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.remote.test.tsx src/components/ThreadSidebar.test.tsx src/contexts/WorkspaceActionsContext.test.tsx && npx tsc --noEmit`
Expected: PASS and 0 TypeScript errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/contexts/WorkspaceActionsContext.tsx desktop/src/hooks/useWorkspaceActions.ts desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.remote.test.tsx
git commit -m "feat(desktop): add kanban menu and persistent row for remote workspaces in ThreadSidebar"
```

---

### Task 3: Multi-Server Support in `SettingsKanbanTab` & `SettingsDialog`

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `desktop/src/components/SettingsKanbanTab.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Test: `desktop/src/components/SettingsKanbanTab.test.tsx`
- Test: `desktop/src/components/SettingsDialog.test.tsx`
- Test: `desktop/src/lib/i18n/i18n.test.tsx`

**Interfaces:**
- Consumes: `EnvironmentServer` from `desktop/src/hooks/useRemoteEnvironments.ts`, `LOCAL_SLOT` / `Slot` from `desktop/src/lib/slots.ts`, `RpcClient` from `desktop/src/lib/rpc.ts`.
- Produces (`SettingsKanbanTab` optional props):
  ```ts
  remoteEnabled?: boolean;
  remoteServers?: EnvironmentServer[];
  initialTargetSlot?: Slot | null;
  getClientForSlot?: (slot: Slot) => RpcClient | null;
  onConnectServer?: (slot: Slot) => Promise<RpcClient | null>;
  onTargetChange?: (slot: Slot) => void;
  ```
- Produces (`SettingsDialog` optional prop):
  - `initialKanbanSlot?: Slot | null;`

- [ ] **Step 1: Write failing tests in `desktop/src/components/SettingsKanbanTab.test.tsx`**

Add a `describe("SettingsKanbanTab remote server switching", ...)` block testing:
1. When `remoteEnabled` is false (or `remoteServers` is empty), no target selector (`[data-kanban-settings-target]`) is rendered.
2. When `remoteEnabled={true}` and `remoteServers={[GPU]}`:
   - Renders `[data-kanban-settings-target]` with buttons for local (`t("settings.models.target.local")`) and `GPU`.
   - Clicking `GPU` when connected (`getClientForSlot("gpu-1")` returns mock remote client): displays `[data-kanban-target-banner]`, reads settings from remote client (`kanban/settingsRead`), and toggling auto-merge writes `kanban/settingsWrite` to the remote client (not local `call`).
   - Clicking `GPU` when disconnected (`getClientForSlot("gpu-1")` returns `null`): displays disconnected placeholder `[data-kanban-remote-disconnected]` with connect button; clicking it calls `onConnectServer("gpu-1")`, and on receiving a client loads settings from it.
   - When `initialTargetSlot="gpu-1"`, selects `gpu-1` on initial mount.
   - Switching from `gpu-1` back to `local` while a `gpu-1` read is still in-flight ignores the stale `gpu-1` response and displays `local` settings.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx`
Expected: FAIL because `SettingsKanbanTab` does not yet support remote target selection.

- [ ] **Step 3: Add i18n keys, implement multi-server switching in `SettingsKanbanTab.tsx`, and wire `SettingsDialog.tsx`**

1. Add the 6 keys to both `desktop/src/lib/i18n/messages/zh/settings.ts` and `desktop/src/lib/i18n/messages/en/settings.ts`:
   - `settings.kanban.target.label`
   - `settings.kanban.targetBanner`
   - `settings.kanban.remoteDisconnected`
   - `settings.kanban.remoteConnectAction`
   - `settings.kanban.remoteConnecting`
   - `settings.kanban.remoteConnectFailed`

2. In `desktop/src/components/SettingsKanbanTab.tsx`:
   - Add the optional remote props (`remoteEnabled`, `remoteServers`, `initialTargetSlot`, `getClientForSlot`, `onConnectServer`, `onTargetChange`).
   - Mirror `SettingsModelsTab.tsx`'s exact target-slot state machine:
     - `selectorActive = remoteEnabled && remoteServers.length > 0`
     - `targetSlot` initialized to `selectorActive ? (initialTargetSlot ?? LOCAL_SLOT) : LOCAL_SLOT`
     - Sync when `initialTargetSlot` changes; fallback to `LOCAL_SLOT` if selected remote server is removed from `remoteServers`.
     - Track `connectedClient: { slot: Slot; client: RpcClient } | null`, `connecting`, `connectError`, `connectSeqRef`, and `targetSeqRef`.
     - On `targetSlot` change: increment `targetSeqRef.current`, increment `connectSeqRef.current`, increment `defaultLatestRef.current` and `autoMergeLatestRef.current`, clear `connecting` / `connectError` / `connectedClient` / form errors / toasts.
     - Derive `effectiveCall: KanbanSettingsCall | null`:
       - If `!selectorActive`: `call`
       - Else if `activeClient`: `(method, params) => activeClient.request(method, params)`
       - Else if `targetSlot === LOCAL_SLOT`: `call`
       - Else: `null` (remote server disconnected — skip `load()` and render disconnected card with one-click connect button).
     - Guard `load`, `refresh`, and all write callbacks (`commitDefaultMaxTasks`, `toggleAutoMerge`, `saveWindows`) by capturing `effectiveCall` and `targetSeq = targetSeqRef.current`, skipping state updates if `targetSeq !== targetSeqRef.current`.
   - Render the target selector group (`data-kanban-settings-target=""`, `role="group"`, `aria-label={tr("settings.kanban.target.label")}`) when `selectorActive`, the remote target banner (`data-kanban-target-banner=""`) when viewing a connected remote server, and the disconnected placeholder (`data-kanban-remote-disconnected=""`) when `effectiveCall === null`.

3. In `desktop/src/components/SettingsDialog.tsx`:
   - Add `initialKanbanSlot?: Slot | null;` prop.
   - Maintain `const [kanbanSlot, setKanbanSlot] = useState<Slot | null>(null);` (cleared alongside `modelsSlot` when dialog closes).
   - Pass `remoteEnabled`, `remoteServers`, `initialTargetSlot={kanbanSlot ?? initialKanbanSlot ?? null}`, `getClientForSlot`, `onConnectServer`, `onTargetChange={setKanbanSlot}` to `<SettingsKanbanTab />`.

- [ ] **Step 4: Run tests and typecheck**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx src/components/SettingsDialog.test.tsx src/lib/i18n/i18n.test.tsx && npx tsc --noEmit`
Expected: PASS and 0 TypeScript errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts desktop/src/components/SettingsKanbanTab.tsx desktop/src/components/SettingsDialog.tsx desktop/src/components/SettingsKanbanTab.test.tsx
git commit -m "feat(desktop): support switching target server in SettingsKanbanTab"
```

---

### Task 4: Wire Multi-Slot Kanban State, RPC Routing, and Lifecycle Cleanup in `App.tsx` & `MainLayout.tsx`

**Files:**
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/hooks/useThreadSelection.ts` (verify `kanbanProject` / `setKanbanProject` usage)
- Modify: `desktop/src/hooks/useComposerActions.ts` (verify `kanbanProject` usage if any)
- Test: `desktop/src/hooks/useThreadSelection.test.tsx` (if signature changes)

**Interfaces:**
- Consumes: `KanbanTarget` & `isSameKanbanTarget` from `desktop/src/lib/kanbanTarget.ts`, updated `ThreadSidebar`, `ProjectKanban`, `SettingsDialog`, `useWorkspaceActions`.
- Produces (`MainLayoutModel["kanban"]`):
  ```ts
  kanban: {
    target: KanbanTarget | null;
    setTarget: (target: KanbanTarget | null) => void;
    addedBySlot: Record<Slot, string[]>;
    guideOpen: boolean;
    setGuideOpen: (open: boolean) => void;
    closeKanbanGuide: () => void;
    settingsInitialTab: SettingsTabId | undefined;
    setSettingsInitialTab: (tab: SettingsTabId | undefined) => void;
    settingsInitialKanbanSlot: Slot | null;
    setSettingsInitialKanbanSlot: (slot: Slot | null) => void;
  }
  ```

- [ ] **Step 1: Inspect `useThreadSelection.ts` and `useComposerActions.ts` references to `kanbanProject`**

Check how `kanbanProject` and `setKanbanProject` are used in `useThreadSelection.ts` and `useComposerActions.ts` so we update them cleanly (both only check `kanbanProject !== null` / call `setKanbanProject(null)` to close kanban on thread select or send).

- [ ] **Step 2: Upgrade `App.tsx` state and actions to slot-bound kanban**

In `desktop/src/App.tsx`:
1. Replace `const [kanbanProject, setKanbanProject] = useState<string | null>(null)` with `const [kanbanTarget, setKanbanTarget] = useState<KanbanTarget | null>(null)` (and keep `setKanbanTargetSafe` wrapping it).
2. Add `const [settingsInitialKanbanSlot, setSettingsInitialKanbanSlot] = useState<Slot | null>(null);` and clear it when `SettingsDialog` closes.
3. Replace `const [kanbanAdded, setKanbanAdded] = useState<string[]>([])` with `const [kanbanAddedBySlot, setKanbanAddedBySlot] = useState<Record<Slot, string[]>>({})`.
4. Add `kanbanInstalledSeqRef = useRef<Map<Slot, number>>(new Map())`.
5. Implement `getKanbanClientForSlot(slot: Slot)`:
   - `slot === LOCAL_SLOT`: `registryRef.current.get(LOCAL_SLOT) ?? clientRef.current`
   - remote slot: `registryRef.current.get(slot) ?? null`
6. Implement `refreshKanbanAddedForSlot(slot: Slot)`:
   - Collect unique project paths for `slot`:
     - `LOCAL_SLOT`: `sess.groupsRef.current.map((g) => g.workspace)`
     - remote `slot`: union of `(sess.remoteWorkspacesBySlot[slot] ?? []).filter((w) => w.exists !== false).map((w) => w.path)` and `(sess.groupsBySlot[slot] ?? []).map((g) => g.workspace)` (read via refs or latest state).
   - Increment `seq` for `slot` in `kanbanInstalledSeqRef`.
   - If `projects.length === 0` or `!client`: set `kanbanAddedBySlot[slot] = []` and return.
   - Request `client.request<{ installed?: string[] }>("kanban/installed", { projects })`; if `seq` is still latest, update `kanbanAddedBySlot[slot] = result.installed ?? []`; on error set `[]`.
7. Implement `refreshKanbanAdded()` to refresh `LOCAL_SLOT` plus all currently `connected` remote slots in parallel.
8. Add effect watching remote slots (`remoteEnabled`, `environmentStatuses`, `sess.remoteWorkspacesBySlot`, `sess.groupsBySlot`):
   - For each connected remote slot, call `void refreshKanbanAddedForSlot(slot)`.
   - For any remote slot whose status is no longer `"connected"`, clear `kanbanAddedBySlot[slot]` if non-empty.
9. Update `addKanban(cwd: string, slot: Slot = LOCAL_SLOT)`:
   - Use `getKanbanClientForSlot(slot)`.
   - If `slot !== LOCAL_SLOT` and `!(sess.remoteWorkspacesBySlot[slot] ?? []).some((w) => w.path === cwd)`: call `await c.request("workspace/add", { path: cwd })` first.
   - Call `await c.request("kanban/add", { project: cwd })`.
   - `await refreshKanbanAddedForSlot(slot)`.
   - If `!hasSeenKanbanGuide()`: `setKanbanTargetSafe({ slot, project: cwd }); setKanbanGuideOpen(true);`.
10. Update `removeKanban(cwd: string, slot: Slot = LOCAL_SLOT)`:
    - Use `getKanbanClientForSlot(slot)`.
    - Call `await c.request("kanban/remove", { project: cwd })`.
    - If `isSameKanbanTarget(kanbanTarget, { slot, project: cwd })`: `setKanbanTarget(null)`.
    - `await refreshKanbanAddedForSlot(slot)`.
11. Wire lifecycle cleanup in `App.tsx`:
    - `onDisconnectRemoteServer(serverId)`: delete `kanbanAddedBySlot[serverId]`, close `kanbanTarget` if `kanbanTarget?.slot === serverId`.
    - `onRemoteServerRemoved(serverId)`: delete `kanbanAddedBySlot[serverId]`, close `kanbanTarget` if `kanbanTarget?.slot === serverId`.
    - `onRemoveRemoteWorkspace(serverId, path)`: filter `path` out of `kanbanAddedBySlot[serverId]`, close `kanbanTarget` if `isSameKanbanTarget(kanbanTarget, { slot: serverId, project: path })`.
    - `flags/set` when `remote_ssh` becomes `false`: keep only `LOCAL_SLOT` in `kanbanAddedBySlot`, close `kanbanTarget` if `kanbanTarget && kanbanTarget.slot !== LOCAL_SLOT`.
12. Wire `useWorkspaceActions` with `setKanbanProject: (cwd, slot = LOCAL_SLOT) => setKanbanTargetSafe(cwd ? { slot, project: cwd } : null)`.

- [ ] **Step 3: Update `MainLayout.tsx` to render slot-bound `ProjectKanban`, `ThreadSidebar`, and `SettingsDialog`**

In `desktop/src/components/MainLayout.tsx`:
1. Pass `kanbanAddedBySlot={kanbanAddedBySlot}`, `kanbanAdded={kanbanAddedBySlot[LOCAL_SLOT] ?? []}`, `activeKanban={kanbanTarget}` to `<ThreadSidebar />`.
2. Build slot-bound `kanbanCall`:
   ```ts
   const kanbanCall = useCallback<RpcCall>(
     (method, params) => {
       if (!kanbanTarget) {
         return Promise.reject(new ConnectionError("disconnected", "no kanban target"));
       }
       const c =
         kanbanTarget.slot === LOCAL_SLOT
           ? (registry.get(LOCAL_SLOT) ?? localRpc() ?? null)
           : (registry.get(kanbanTarget.slot) ?? null);
       if (!c) {
         return Promise.reject(new ConnectionError("disconnected", "slot not connected"));
       }
       return c.request(method, params);
     },
     [kanbanTarget, registry, localRpc],
   );
   ```
3. Resolve `kanbanServerLabel`:
   ```ts
   const kanbanServerLabel =
     kanbanTarget && kanbanTarget.slot !== LOCAL_SLOT
       ? (() => {
           const srv = environmentServers.find((s) => s.id === kanbanTarget.slot);
           return srv ? srv.label?.trim() || srv.host || srv.id : kanbanTarget.slot;
         })()
       : null;
   ```
4. Render `<ProjectKanban>` when `kanbanTarget !== null`:
   ```tsx
   <ProjectKanban
     key={`${kanbanTarget.slot}:${kanbanTarget.project}`}
     enabled
     isMobile={isMobile}
     project={kanbanTarget.project}
     serverLabel={kanbanServerLabel}
     call={kanbanCall}
     onOpenThread={(threadId) => {
       const targetSlot = kanbanTarget.slot;
       setKanbanTarget(null);
       focusSlot(targetSlot);
       void selectThread(threadId, { reveal: true, slot: targetSlot });
     }}
     onOpenSettings={() => {
       setSettingsInitialKanbanSlot(kanbanTarget.slot);
       setSettingsInitialTab("kanban");
       prefs.setSettingsOpen(true);
     }}
     onOpenGuide={() => setKanbanGuideOpen(true)}
     onClose={() => setKanbanTarget(null)}
   />
   ```
5. Pass `initialKanbanSlot={settingsInitialKanbanSlot}` to `<SettingsDialog />` and clear `setSettingsInitialKanbanSlot(null)` inside `SettingsDialog`'s `onClose`.

- [ ] **Step 4: Run existing test suite & typecheck**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/hooks/useThreadSelection.test.tsx src/hooks/useComposerActions.test.tsx src/App.test.tsx`
Expected: PASS and 0 TypeScript errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/components/MainLayout.tsx desktop/src/hooks/useThreadSelection.ts desktop/src/hooks/useComposerActions.ts
git commit -m "feat(desktop): wire multi-slot kanban state, RPC routing, and lifecycle cleanup"
```

---

### Task 5: End-to-End `App.test.tsx` Coverage, Full Verification & Project Management Docs

**Files:**
- Modify: `desktop/src/App.test.tsx`
- Modify: `docs/project-management/` (update the relevant module file and `docs/project-management/README.md` count per CLAUDE.md)

**Interfaces:**
- Consumes: All remote kanban flows wired in Tasks 1–4.

- [ ] **Step 1: Add end-to-end remote workspace kanban tests in `desktop/src/App.test.tsx`**

Add a `describe("App 远程工作区看板支持", ...)` suite in `desktop/src/App.test.tsx` covering:
1. **Auto-discovery & persistent row**: Connecting a remote server (`gpu-1`) triggers `kanban/installed` on the remote client (not local client) for `/srv/app`; when remote returns `{ installed: ["/srv/app"] }`, expanding the remote workspace renders `[data-kanban-row="remote:gpu-1:/srv/app"]`.
2. **Add kanban on remote workspace**: Right-clicking a connected remote workspace without kanban and clicking `[data-remote-menu-add-kanban]` sends `kanban/add` with `{ project: "/srv/app" }` to the remote client (and NOT the local client), then refreshes remote `kanban/installed`.
3. **Open remote board, server badge, card thread navigation, and settings jump**:
   - Clicking `[data-kanban-row="remote:gpu-1:/srv/app"]` sends `kanban/board` to the remote client and renders `[data-kanban-server-badge]` with `"构建机"`.
   - Clicking the board header's「并发设置」button opens Settings -> Kanban tab with `gpu-1` pre-selected and reads `kanban/settingsRead` from the remote client.
   - Clicking a card's thread link closes the kanban board, focuses `gpu-1`, and opens that thread from the remote client.
4. **Disconnect cleanup**: Clicking「断开服务器」while viewing `gpu-1`'s kanban board closes the kanban board and clears `gpu-1`'s installed kanban rows.

- [ ] **Step 2: Run full desktop verification**

Run: `cd desktop && npx tsc --noEmit && npm test`
Expected: 0 TypeScript errors and all Vitest suites PASS.

- [ ] **Step 3: Update project-management tracking**

Check `docs/project-management/README.md` and the corresponding desktop/remote module file, add the completed entry with verifiable criteria (code paths + test command), and keep counts in `docs/project-management/README.md` accurate.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/App.test.tsx docs/project-management/
git commit -m "test(desktop): add end-to-end tests and progress record for remote workspace kanban"
```
