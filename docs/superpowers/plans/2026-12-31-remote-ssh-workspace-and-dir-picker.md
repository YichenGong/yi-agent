# Remote SSH Unified Workspace & Collapsible Dir Picker Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the flat double-click-only `RemoteDirPicker` with a folders-only collapsible tree picker supporting inline folder creation, and replace the whole-page `EnvironmentSwitcher` with unified side-by-side local and remote workspaces with on-demand SSH connection and implicit slot routing.

**Architecture:** Keep `yi-agent-app-server` SSH-agnostic by storing per-server remote workspaces in Tauri's `remote.json` (`RemoteServer.workspaces`, backwards-compatible v2) and adding `fs/createDir` (`Scope::Admin`) to `app-server`. On the desktop frontend, merge local and remote workspaces into a single `UnifiedWorkspace` view model backed by `groupsBySlot: Record<Slot, WorkspaceGroup[]>`, removing `EnvironmentSwitcher` and turning `activeSlot` into the implicit slot of the focused thread or draft.

**Tech Stack:** Rust (`yi-agent-app-server`, Tauri `src-tauri`), TypeScript, React 19, Tailwind CSS, Vitest, Cargo Nextest.

## Global Constraints

- `remote_ssh` remains gated behind the dev-only feature flag (`remote_gate()` on Tauri commands; zero UI trace when `remoteEnabled === false` or on iOS/non-Tauri clients).
- `yi-agent-app-server` must remain SSH-agnostic; local `workspaces.json` stores only local directories.
- `remote.json` stays `version: 2` and must deserialize existing files without a `workspaces` field as an empty list.
- Every new non-cleanup `remote_*` Tauri command must be guarded by `remote_gate()` so `every_remote_command_is_gated_or_is_cleanup` stays green.
- All user-visible strings must be localized via `desktop/src/lib/i18n` (both `zh-CN` and `en`).
- Never commit directly to `main`; run `cargo fmt --all` and `just ci-fast` before task commits, and `just ci` + `npm --prefix desktop test` before merge.

---

### Task 1: Add `fs/createDir` RPC to `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs`

**Interfaces:**
- Consumes: existing `resolve_target_path` and `Scope::Admin` guard in `rpc/fs.rs`
- Produces: RPC method `"fs/createDir"` taking `{ parent: string, name: string }` and returning `{ name: string, path: string, isDir: true }`

- [ ] **Step 1: Write failing unit tests for `create_dir_entry` and `fs/createDir` validation**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs` inside `#[cfg(test)] mod tests`, add tests covering:
```rust
#[test]
fn create_dir_entry_creates_child_and_returns_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let res = create_dir_entry(
        Some(tmp.path().to_str().unwrap()),
        "new-project",
        Some(tmp.path()),
    )
    .expect("create_dir_entry should succeed");
    assert_eq!(res["name"], "new-project");
    assert_eq!(res["isDir"], true);
    let created = PathBuf::from(res["path"].as_str().unwrap());
    assert!(created.is_dir());
}

#[test]
fn create_dir_entry_rejects_invalid_names_and_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().to_str().unwrap();
    for bad in ["", "   ", ".", "..", "a/b", "a\\b", "a\0b"] {
        assert!(
            create_dir_entry(Some(parent), bad, Some(tmp.path())).is_err(),
            "expected `{bad:?}` to be rejected"
        );
    }
    std::fs::create_dir(tmp.path().join("exists")).unwrap();
    let dup = create_dir_entry(Some(parent), "exists", Some(tmp.path()));
    assert!(dup.is_err());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(create_dir_entry)'`
Expected: FAIL with `cannot find function 'create_dir_entry'`

- [ ] **Step 3: Implement `create_dir_entry` and `"fs/createDir"` handler arm in `rpc/fs.rs`**

Add `create_dir_entry` helper and wire `"fs/createDir"` inside `handle()` right after `"fs/listDir"`:
```rust
pub(crate) fn create_dir_entry(
    raw_parent: Option<&str>,
    raw_name: &str,
    home: Option<&Path>,
) -> Result<Value, String> {
    let name = raw_name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("invalid directory name `{raw_name}`"));
    }
    let parent_path = resolve_target_path(raw_parent, home)?;
    let canonical_parent = std::fs::canonicalize(&parent_path)
        .map_err(|e| format!("cannot access `{}`: {e}", parent_path.display()))?;
    if !canonical_parent.is_dir() {
        return Err(format!("`{}` is not a directory", canonical_parent.display()));
    }
    let target = canonical_parent.join(name);
    if target.exists() {
        return Err(format!("`{}` already exists", target.display()));
    }
    std::fs::create_dir(&target)
        .map_err(|e| format!("cannot create `{}`: {e}", target.display()))?;
    Ok(json!({
        "name": name,
        "path": target.to_string_lossy(),
        "isDir": true,
    }))
}
```
And in `handle()`:
```rust
"fs/createDir" => {
    if !state
        .require_scope(&id, crate::protocol::Scope::Admin)
        .await?
    {
        return Ok(Flow::Continue);
    }
    let raw_parent = req.params.get("parent").and_then(Value::as_str).map(str::to_string);
    let raw_name = match req.params.get("name").and_then(Value::as_str) {
        Some(n) => n.to_string(),
        None => {
            state
                .respond(id, Err(crate::protocol::RpcError::invalid_params("missing `name`")))
                .await?;
            return Ok(Flow::Continue);
        }
    };
    let home = crate::server::home_dir();
    let created = tokio::task::spawn_blocking(move || {
        create_dir_entry(raw_parent.as_deref(), &raw_name, Some(home.as_path()))
    })
    .await;
    let result = match created {
        Ok(res) => res,
        Err(join_err) => Err(join_err.to_string()),
    };
    state
        .respond(id, result.map_err(crate::protocol::RpcError::invalid_params))
        .await?;
}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::fs)'`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs
git commit -m "feat(app-server): add fs/createDir RPC for remote folder creation"
```

---

### Task 2: Extend Tauri `remote.json` with `workspaces` and `remote_workspace_*` commands

**Files:**
- Modify: `desktop/src-tauri/src/remote/profile.rs`
- Modify: `desktop/src-tauri/src/remote/config.rs`
- Modify: `desktop/src-tauri/src/remote/rpc.rs`
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src-tauri/src/lib.rs`

**Interfaces:**
- Consumes: `RemoteConfig`, `load`/`save` in `remote/config.rs`, `remote_gate()` in `bridge.rs`
- Produces:
  - `RemoteServer.workspaces: Vec<String>` (serialized in `remote.json` & `remote_list`)
  - Tauri commands `remote_workspace_add(server_id: String, path: String)` and `remote_workspace_remove(server_id: String, path: String)` returning `{ enabled: true, servers: Vec<RemoteServer> }`

- [ ] **Step 1: Write failing Rust unit tests for `workspaces` serialization & helpers**

In `desktop/src-tauri/src/remote/config.rs` tests, add:
```rust
#[test]
fn v2_without_workspaces_field_loads_as_empty_vec() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("remote.json");
    std::fs::write(
        &path,
        r#"{"version":2,"servers":[{"id":"gpu","label":"GPU","host":"u@h"}]}"#,
    )
    .unwrap();
    let cfg = load(&path);
    assert_eq!(cfg.servers.len(), 1);
    assert!(cfg.servers[0].workspaces.is_empty());
}

#[test]
fn add_and_remove_server_workspace_dedupes_and_is_idempotent() {
    let mut cfg = RemoteConfig {
        version: CONFIG_VERSION,
        servers: vec![server("gpu")],
    };
    add_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
    add_workspace(&mut cfg, "gpu", "/home/u/b").unwrap();
    add_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
    assert_eq!(cfg.servers[0].workspaces, vec!["/home/u/a", "/home/u/b"]);
    assert!(add_workspace(&mut cfg, "gpu", "relative/path").is_err());
    assert!(add_workspace(&mut cfg, "missing", "/home/u/a").is_err());
    remove_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
    remove_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
    assert_eq!(cfg.servers[0].workspaces, vec!["/home/u/b"]);
}
```

- [ ] **Step 2: Run Tauri unit tests to verify failure**

Run: `cd desktop/src-tauri && cargo test remote::config::tests`
Expected: FAIL because `workspaces` field and `add_workspace`/`remove_workspace` do not exist yet.

- [ ] **Step 3: Add `workspaces` to `RemoteServer`, add config helpers, preserve `workspaces` in `remote_upsert`, and register `remote_workspace_add`/`remote_workspace_remove`**

1. In `desktop/src-tauri/src/remote/profile.rs`: add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub workspaces: Vec<String>` to `RemoteServer` and update struct literals in tests.
2. In `desktop/src-tauri/src/remote/config.rs`: add `add_workspace(cfg: &mut RemoteConfig, server_id: &str, raw_path: &str) -> Result<(), String>` (trim, require starts with `/` and no `\0`, dedupe & insert at index 0) and `remove_workspace(cfg: &mut RemoteConfig, server_id: &str, raw_path: &str) -> Result<(), String>`.
3. In `desktop/src-tauri/src/bridge.rs`:
   - In `remote_upsert`: when updating an existing server, preserve `existing.workspaces.clone()` onto the updated `RemoteServer`.
   - Add `#[tauri::command] pub async fn remote_workspace_add(state: ..., server_id: String, path: String)` and `remote_workspace_remove(state: ..., server_id: String, path: String)` guarded by `let _gate = remote_gate(&state)?;`, mutating `remote.json` via `load`/`add_workspace|remove_workspace`/`save` and returning `json!({ "enabled": true, "servers": cfg.servers })`.
4. In `desktop/src-tauri/src/lib.rs`: register `bridge::remote_workspace_add` and `bridge::remote_workspace_remove` in `tauri::generate_handler!`.

- [ ] **Step 4: Run Tauri unit tests including gate audit**

Run: `cd desktop/src-tauri && cargo test`
Expected: PASS (including `every_remote_command_is_gated_or_is_cleanup`).

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/ desktop/src-tauri/src/bridge.rs desktop/src-tauri/src/lib.rs
git commit -m "feat(desktop): persist remote workspaces per server in remote.json"
```

---

### Task 3: Create Frontend Unified Workspace Model & Helpers

**Files:**
- Create: `desktop/src/lib/unifiedWorkspace.ts`
- Create: `desktop/src/lib/unifiedWorkspace.test.ts`
- Modify: `desktop/src/RemoteSettings.tsx` (add `workspaces?: string[]` to `RemoteServerView`)

**Interfaces:**
- Consumes: `Workspace` (`../lib/protocol`), `LOCAL_SLOT` (`../lib/slots`), `RemoteServerView` (`../RemoteSettings`), `StatusRow` (`../hooks/useRemoteEnvironments`)
- Produces:
  - `UnifiedWorkspace` union type (`kind: "local" | "remote"`)
  - `remoteWorkspaceKey(serverId: string, path: string): string` (`remote:${serverId}:${path}`)
  - `mergeUnifiedWorkspaces(localWorkspaces, remoteEnabled, servers, statuses, remoteWorkspacesBySlot): UnifiedWorkspace[]`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/unifiedWorkspace.test.ts`**

Test:
- Local workspaces keep `key === path` and `kind === "local"`.
- Remote workspaces get `key === "remote:<serverId>:<path>"`, `kind === "remote"`, `serverLabel` falling back to `host`, and live `connectionState` from `statuses`.
- When `remoteEnabled === false`, only local workspaces are returned.
- Deduplicates paths present in both `server.workspaces` (persisted) and `remoteWorkspacesBySlot[server.id]` (from live `workspace/list`), preserving `exists` from live listing when connected.

- [ ] **Step 2: Run test to verify failure**

Run: `npm --prefix desktop test -- unifiedWorkspace`
Expected: FAIL (module not found)

- [ ] **Step 3: Implement `desktop/src/lib/unifiedWorkspace.ts` and add `workspaces?: string[]` to `RemoteServerView`**

Implement `UnifiedWorkspace`, `remoteWorkspaceKey`, `parseWorkspaceKey`, and `mergeUnifiedWorkspaces` cleanly with pure functions and zero side effects.

- [ ] **Step 4: Run tests to verify pass**

Run: `npm --prefix desktop test -- unifiedWorkspace`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/unifiedWorkspace.ts desktop/src/lib/unifiedWorkspace.test.ts desktop/src/RemoteSettings.tsx
git commit -m "feat(desktop): add unified local/remote workspace view model"
```

---

### Task 4: Rebuild `RemoteDirPicker` as Collapsible Folder Tree with Inline New Folder

**Files:**
- Modify: `desktop/src/components/RemoteDirPicker.tsx`
- Modify: `desktop/src/components/RemoteDirPicker.test.tsx`
- Modify: `desktop/src/lib/i18n/zh-CN.ts` and `desktop/src/lib/i18n/en.ts` (add new i18n keys for new folder, empty folder, unsupported createDir, etc.)

**Interfaces:**
- Consumes: `RemoteDirClient` (`fs/listDir`, `fs/createDir`)
- Produces: updated `RemoteDirPicker` component (same external props `open`, `serverLabel`, `client`, `onSelect`, `onClose`, so all callers stay cleanly typed)

- [ ] **Step 1: Write failing tests in `desktop/src/components/RemoteDirPicker.test.tsx`**

Cover:
1. Opens and loads `$HOME` as tree root, filters out `isDir: false` files, selects root by default.
2. Clicking the `▸` chevron on a folder calls `fs/listDir` for that folder and expands its child folders inline; clicking `▾` collapses without re-fetching.
3. Single-clicking a folder row selects it (`aria-selected="true"`) and clicking the bottom Select button calls `onSelect(thatFolderPath)` directly without double-clicking into it.
4. Double-clicking a folder row toggles expand/collapse.
5. Typing a path and pressing Enter re-roots the tree; toggling "Show hidden" reloads root and expanded dirs with `includeHidden: true`.
6. Clicking "New Folder" opens an inline input under `selectedPath ?? rootPath`; pressing Enter calls `fs/createDir { parent, name }`, refreshes parent children, expands parent, and selects the newly created folder.
7. When `fs/createDir` fails with JSON-RPC `-32601` (`Method not found`), displays an inline upgrade hint without crashing.
8. Stale responses are discarded and `client === null` shows disconnected state.

- [ ] **Step 2: Run tests to verify failure**

Run: `npm --prefix desktop test -- RemoteDirPicker`
Expected: FAIL against the old flat-list implementation.

- [ ] **Step 3: Implement collapsible folder tree + inline New Folder in `RemoteDirPicker.tsx` and add i18n keys**

Key implementation details:
- Track `rootPath`, `rootParent`, `expandedDirs: Set<string>`, `childrenByDir: Record<string, RemoteDirEntry[]>`, `loadingDirs: Set<string>`, `errorByDir: Record<string, string>`, `selectedPath: string | null`, and `creatingIn: string | null` + `newFolderName: string` + `creating: boolean` + `createError: string | null`.
- Filter `entries.filter((e) => e.isDir)` when storing into `childrenByDir`.
- Render recursive `renderTreeNodes(parentPath, depth)` using `role="treeitem"`, `aria-expanded`, `aria-selected`, `paddingLeft: depth * 16 + 8`.
- Bottom confirm button submits `selectedPath ?? rootPath`.

- [ ] **Step 4: Run tests to verify pass**

Run: `npm --prefix desktop test -- RemoteDirPicker`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/RemoteDirPicker.tsx desktop/src/components/RemoteDirPicker.test.tsx desktop/src/lib/i18n/
git commit -m "feat(desktop): rebuild RemoteDirPicker as collapsible tree with new folder"
```

---

### Task 5: Multi-Slot Session State (`groupsBySlot`), On-Demand Connect & Remove `EnvironmentSwitcher`

**Files:**
- Modify: `desktop/src/hooks/useSessionState.ts`
- Modify: `desktop/src/hooks/useSlotSwitching.ts`
- Modify: `desktop/src/hooks/useRemoteEnvironments.ts` (expose `addRemoteWorkspace` / `removeRemoteWorkspace` invoking `remote_workspace_add`/`remote_workspace_remove`)
- Modify: `desktop/src/hooks/notificationRouter.ts` (refresh `groupsBySlot[slot]` on `thread/listChanged`)
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Delete: `desktop/src/components/EnvironmentSwitcher.tsx` and `desktop/src/components/EnvironmentSwitcher.test.tsx` (if present)

**Interfaces:**
- Consumes: `ClientRegistry`, `useRemoteEnvironments`, `mergeUnifiedWorkspaces`
- Produces:
  - `ensureSlotConnected(slot: Slot): Promise<RpcClient | null>` (idempotent on-demand SSH connect + handshake + initial `workspace/list` & `thread/listAll` for that slot)
  - `focusSlot(slot: Slot)` (silently aligns `activeSlotRef`, `registry.setActive`, `clientRef`, transcript/diff residency without clearing sidebar `groupsBySlot`)
  - `groupsBySlot` / `remoteWorkspacesBySlot` / `unifiedWorkspaces` passed into `MainLayout`

- [ ] **Step 1: Write/update unit tests for `useSlotSwitching` / `ensureSlotConnected` & multi-slot state**

Add tests verifying:
- `ensureSlotConnected("gpu")` calls `remote_connect`, connects `RpcClient`, and refreshes only `"gpu"` slot without clearing `"local"` `groupsBySlot`.
- `focusSlot("gpu")` updates `activeSlotRef` and `clientRef` without resetting sidebar groups.
- Deleting a remote server removes its `groupsBySlot` entry and falls back to `"local"` if focused on it.

- [ ] **Step 2: Run tests to verify failure**

Run: `npm --prefix desktop test -- useSlotSwitching`
Expected: FAIL

- [ ] **Step 3: Implement multi-slot state, `ensureSlotConnected`, `focusSlot`, and remove `EnvironmentSwitcher`**

Update `useSessionState.ts`, `useSlotSwitching.ts`, `useRemoteEnvironments.ts`, `notificationRouter.ts`, `App.tsx`, and `MainLayout.tsx`:
- Remove `EnvironmentSwitcher` import and prop from `MainLayout.tsx` and `ThreadSidebar.tsx`.
- Update `useDynamicIsland.ts` (`island://open-thread`) to call `ensureSlotConnected(slot)` + `focusSlot(slot)` + `selectThread(threadId, slot)`.
- Ensure `remotePickerSlot` state tracks which server `RemoteDirPicker` is currently browsing (instead of assuming `activeSlot`), so user can browse a remote server's folders even while focused on a local thread.

- [ ] **Step 4: Run tests & typecheck**

Run: `npm --prefix desktop test && npm --prefix desktop run typecheck`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/
git commit -m "feat(desktop): replace EnvironmentSwitcher with multi-slot implicit routing"
```

---

### Task 6: Unified Sidebar Rendering & New Session `WorkspaceBubble` / `+` Menu

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/WorkspaceBubble.tsx`
- Modify: `desktop/src/lib/draftThread.ts`
- Modify: `desktop/src/lib/newThreadDefaults.ts`
- Modify: `desktop/src/hooks/useDraftThreadLifecycle.ts`
- Modify: `desktop/src/hooks/useThreadMutations.ts`
- Create/Modify: `desktop/src/components/WorkspaceBubble.test.tsx`

**Interfaces:**
- Consumes: `UnifiedWorkspace`, `ensureSlotConnected`, `focusSlot`, `onOpenRemoteSettings(autoOpenAddForm?: boolean)`, `onBrowseRemoteServer(serverId: string)`
- Produces:
  - Unified local + remote workspace rendering in `ThreadSidebar` (server badge, status dot, on-demand connect on expand, inline error/retry/trust-host actions, remote context menu)
  - `DraftThread.slot: Slot`
  - `WorkspaceBubble` and sidebar `+` menu with remote server options & Settings → Remote jump

- [ ] **Step 1: Write failing tests in `desktop/src/components/WorkspaceBubble.test.tsx`**

Cover:
1. Renders both local and remote workspaces with server badge on remote items; selecting a remote workspace calls `onSelect(path, serverId)`.
2. When `remoteEnabled === true` and `remoteServers.length === 0`, renders "Add remote workspace..." and clicking calls `onManageRemoteServers(true)`.
3. When `remoteEnabled === true` and `remoteServers.length > 0`, renders one item per server (`onBrowseRemoteServer(server.id)`) plus "Manage remote servers..." (`onManageRemoteServers(false)`).
4. When `remoteEnabled === false`, renders no remote options at all.

- [ ] **Step 2: Run tests to verify failure**

Run: `npm --prefix desktop test -- WorkspaceBubble`
Expected: FAIL

- [ ] **Step 3: Implement unified `ThreadSidebar`, `DraftThread.slot`, `WorkspaceBubble`, and sidebar `+` menu**

- In `ThreadSidebar.tsx`:
  - Render `UnifiedWorkspace[]` with `key = ws.key` for expansion persistence.
  - When user expands a `kind === "remote"` workspace whose `connectionState !== "connected"`, invoke `onConnectRemoteWorkspace(ws.serverId)` and render inline connecting/installing/error row (with Retry / Trust Host / Open Remote Settings buttons on error).
  - Remote workspace context menu: "New thread here" (`onNew(ws.path, ws.slot)`), "Disconnect server" (when connected/connecting), "Remove from list" (`onRemoveRemoteWorkspace(ws.serverId, ws.path)`).
  - Sidebar `+` button: when `remoteEnabled`, open lightweight `Popover` menu with Local Browse + per-server Remote Browse + Manage Remote Servers; otherwise direct local browse.
- In `draftThread.ts`, `newThreadDefaults.ts`, `useDraftThreadLifecycle.ts`, `useThreadMutations.ts`:
  - Carry `slot: Slot` on `DraftThread` and align `activeSlot` when selecting or submitting a draft.
  - When `RemoteDirPicker` confirms a folder for `remotePickerSlot`, call remote `workspace/add { path }` AND `addRemoteWorkspace(remotePickerSlot, path)`, expand `remoteWorkspaceKey(remotePickerSlot, path)`, and set draft to `{ slot: remotePickerSlot, cwd: path }`.

- [ ] **Step 4: Run tests & typecheck**

Run: `npm --prefix desktop test && npm --prefix desktop run typecheck`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/
git commit -m "feat(desktop): unify local and remote workspaces in sidebar and new session"
```

---

### Task 7: Settings Page Integration (`RemoteSettings` & `SettingsModelsTab` Target Selector)

**Files:**
- Modify: `desktop/src/RemoteSettings.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.test.tsx` (or create if absent)

**Interfaces:**
- Consumes: `RemoteServerView` (with `workspaces`), `ensureSlotConnected`, `getClientForSlot`, `onBrowseRemoteServer`, `onRemoveRemoteWorkspace`
- Produces:
  - `RemoteSettings` without "Switch to server", with "Add folder", "Configure models", saved workspaces list, and `autoOpenAddForm` support
  - `SettingsModelsTab` with target server selector (`local` | `serverId`), one-click connect prompt when target is offline, and `initialTargetSlot` jump from `remoteNeedsModels` or `RemoteSettings`

- [ ] **Step 1: Write failing tests for `SettingsModelsTab` target switching & `RemoteSettings` actions**

Cover:
1. When `remoteServers.length > 0`, `SettingsModelsTab` renders target selector (`Local` + each server); switching to a connected remote server calls `model/list` on that server's client and displays `TargetServerBanner`.
2. Switching to a disconnected remote server renders the connect prompt; clicking "Connect & load models" invokes `onConnectServer(serverId)` and loads models once connected.
3. `RemoteSettings` no longer renders "Switch to server", renders "Add folder" and "Configure models" buttons, and auto-opens the add-server form when `autoOpenAddForm` is true.

- [ ] **Step 2: Run tests to verify failure**

Run: `npm --prefix desktop test -- SettingsModelsTab RemoteSettings`
Expected: FAIL

- [ ] **Step 3: Implement `RemoteSettings`, `SettingsModelsTab`, and `SettingsDialog` wiring**

- Pass `settingsInitialModelsSlot` alongside `settingsInitialTab` and `settingsAutoAddRemoteServer` through `MainLayout` → `SettingsDialog` (clearing all three on close).
- Wire `remoteNeedsModels` prompt banner to open Settings → `models` with `settingsInitialModelsSlot = activeSlot`.

- [ ] **Step 4: Run tests & typecheck**

Run: `npm --prefix desktop test && npm --prefix desktop run typecheck`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/
git commit -m "feat(desktop): link RemoteSettings and SettingsModelsTab target selector"
```

---

### Task 8: Project Progress Update & Full Verification

**Files:**
- Modify: `docs/project-management/remote-ssh.md`
- Modify: `docs/project-management/README.md` (if counts change)

- [ ] **Step 1: Update `docs/project-management/remote-ssh.md`**

Record the completed unified remote workspace model, collapsible `RemoteDirPicker` with `fs/createDir`, removal of `EnvironmentSwitcher`, and `SettingsModelsTab` target switcher with verifiable criteria (file paths + test commands).

- [ ] **Step 2: Run full verification**

Run:
1. `cd yi-agent-rs && cargo fmt --all && just ci`
2. `cd desktop/src-tauri && cargo test`
3. `npm --prefix desktop test && npm --prefix desktop run typecheck`

Expected: All green with zero warnings/errors.

- [ ] **Step 3: Visual inspection via `ui-screenshot` skill**

Inspect desktop UI fixtures (sidebar, workspace bubble, remote dir picker) to confirm layout and theming in both light and dark themes.

- [ ] **Step 4: Commit**

```bash
git add docs/project-management/
git commit -m "docs(pm): record remote ssh unified workspace and tree dir picker"
```
