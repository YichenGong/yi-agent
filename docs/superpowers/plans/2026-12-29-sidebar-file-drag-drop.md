# Sidebar File Explorer Drag-and-Drop Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable VS Code-style drag-and-drop in the right sidebar Files tab (`FileExplorerPane`), supporting both internal pointer-based move of files/folders and external OS (Finder/Explorer) drag-and-drop copy into specific folders or the workspace root, with overwrite confirmation and open-tab path synchronization.

**Architecture:** Extend `yi-agent-app-server`'s `thread/fs/*` RPC suite with `thread/fs/move` (workspace-confined rename) and `thread/fs/importExternal` (`Scope::Admin`-gated recursive copy with atomic conflict pre-scan), exporting TypeScript bindings via `ts-rs`. On the desktop frontend, extract a single-subscription multi-target `DragDropRouter` around Tauri's window-level `onDragDropEvent`, implement pointer-based internal drag-and-drop in `FileExplorerPane` (avoiding macOS WKWebView HTML5 DnD interception), share target-directory resolution, 600ms auto-expand, and overwrite confirmation modal across both drag sources, and synchronize moved paths into `useWorkspaceTabs` and `FileTabView`.

**Tech Stack:** Rust (`yi-agent-app-server`, `ts-rs`, `tokio`, `serde_json`), TypeScript / React 19 / Tailwind CSS / Vitest (`desktop/`), Tauri v2 (`@tauri-apps/api/webview`).

## Global Constraints

- **Never use HTML5 `draggable` / `onDragOver` / `onDrop` for internal tree DnD**: Tauri v2 `dragDropEnabled=true` consumes drag events in macOS WKWebView; internal DnD MUST use Pointer Events with `e.preventDefault()` on `pointerdown`.
- **Single window-level Tauri drag-drop subscription**: Keep exactly one `getCurrentWebview().onDragDropEvent` subscription in `App.tsx`, routed to multiple targets (composer + file explorer).
- **Platform coordinate scaling**: Reuse `isWindows() ? (globalThis.devicePixelRatio || 1) : 1` (never divide by `devicePixelRatio` on macOS/Linux).
- **Workspace confinement & scope gating**: `thread/fs/move` must strictly confine both `sourcePath` and `targetDir` inside `thread_cwd(threadId)`. `thread/fs/importExternal` must require `Scope::Admin` and enforce `MAX_IMPORT_ENTRIES = 10_000` and `MAX_IMPORT_BYTES = 512 MiB`.
- **Conflict semantics**: Normal move/copy executes without a confirmation prompt; when a target already exists and `overwrite: false`, backend returns JSON-RPC `-32602` with `data.code = "already_exists"` without mutating disk, and frontend prompts Overwrite / Cancel before retrying with `overwrite: true`.
- **Commit & CI**: Follow conventional commits (`<= 72` chars, no `Co-Authored-By`). Run `just bindings-check`, `just ci-fast`, and `cd desktop && npm test && npm run typecheck`.

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs` — add `ThreadFsMoveResult` and `ThreadFsImportResult` with `ts-rs` export.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs` — add `thread/fs/move`, `thread/fs/importExternal`, structured `already_exists` error, and unit tests.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt` — register `thread/fs/importExternal` and `thread/fs/move`.
- Generated: `desktop/src/lib/generated/ThreadFsMoveResult.ts`, `desktop/src/lib/generated/ThreadFsImportResult.ts`.
- Modify: `desktop/src/lib/threadFs.ts` & `desktop/src/lib/threadFs.test.ts` — add `already_exists` error parsing, `moveThreadFsEntry`, and `importExternalFiles`.
- Create: `desktop/src/lib/fileTreeDnd.ts` & `desktop/src/lib/fileTreeDnd.test.ts` — pure helpers for drop target resolution, move validation, and expanded/cache remapping.
- Modify: `desktop/src/hooks/useDragDropPaths.ts` — export `toCssDropPosition`.
- Create: `desktop/src/lib/dragDropRouter.ts` & `desktop/src/lib/dragDropRouter.test.ts` — pure multi-target window drop router.
- Create: `desktop/src/contexts/DragDropContext.tsx` — React context + `useDragDropTarget` hook wired into `App.tsx`.
- Modify: `desktop/src/App.tsx` — wrap app in `DragDropProvider` driven by the single `subscribeDragDrop` subscription, and register `composerCardRef` through it.
- Modify: `desktop/src/hooks/useWorkspaceTabs.ts` & `desktop/src/hooks/useWorkspaceTabs.test.ts` — add `remapFileTabPaths`.
- Modify: `desktop/src/components/files/FileTabView.tsx` & `desktop/src/components/files/FileTabView.test.tsx` — preserve unsaved `draft` when `path` changes on the same thread due to a move.
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`, `desktop/src/lib/i18n/messages/zh/shell.ts` — add overwrite dialog and DnD error i18n keys.
- Modify: `desktop/src/components/files/FileExplorerPane.tsx` & `desktop/src/components/files/FileExplorerPane.test.tsx` — wire internal Pointer DnD, external `useDragDropTarget`, 600ms auto-expand, overwrite modal, inline error banner, and partial refresh.
- Modify: `desktop/src/components/ThreadDetailPanel.tsx` — connect `onEntryMoved` to `workspaceTabs.remapFileTabPaths`.

---

### Task 1: Backend `thread/fs/move` RPC & Protocol Bindings

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs:1201-1216`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
- Generated: `desktop/src/lib/generated/ThreadFsMoveResult.ts`

**Interfaces:**
- Produces RPC `thread/fs/move`:
  - Request: `{ threadId: string, sourcePath: string, targetDir: string, overwrite?: boolean }`
  - Response `ThreadFsMoveResult`: `{ fromPath: string, toPath: string, moved: boolean }`
  - Conflict error (`-32602`): `data: { code: "already_exists", targetPath: string, isDir: boolean }`

- [ ] **Step 1: Add `ThreadFsMoveResult` to `protocol_responses.rs` and update `thread_methods_baseline.txt`**

In `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`, right after `ThreadFsReadBinaryResult`:

```rust
/// `thread/fs/move` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsMoveResult {
    pub from_path: String,
    pub to_path: String,
    pub moved: bool,
}
```

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`, insert `thread/fs/move` in alphabetical order between `thread/fs/list` and `thread/fs/readBinary`.

- [ ] **Step 2: Write failing unit tests for `thread/fs/move` in `rpc/thread/fs.rs`**

Add tests in `#[cfg(test)] mod tests` of `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`:

```rust
#[test]
fn move_file_and_dir_within_workspace() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("src/sub")).unwrap();
    fs::create_dir_all(tmp.path().join("dst")).unwrap();
    fs::write(tmp.path().join("src/a.txt"), "hello").unwrap();

    // Move file into dst
    let res = move_inner(tmp.path(), "src/a.txt", "dst", false).unwrap();
    assert_eq!(res.from_path, "src/a.txt");
    assert_eq!(res.to_path, "dst/a.txt");
    assert!(res.moved);
    assert!(!tmp.path().join("src/a.txt").exists());
    assert_eq!(fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(), "hello");

    // Move file back to workspace root ("")
    let res_root = move_inner(tmp.path(), "dst/a.txt", "", false).unwrap();
    assert_eq!(res_root.to_path, "a.txt");
    assert!(res_root.moved);
    assert!(tmp.path().join("a.txt").exists());

    // Move folder into dst
    let res_dir = move_inner(tmp.path(), "src", "dst", false).unwrap();
    assert_eq!(res_dir.to_path, "dst/src");
    assert!(res_dir.moved);
    assert!(tmp.path().join("dst/src/sub").is_dir());
}

#[test]
fn move_noop_same_parent_and_rejects_self_or_descendant() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("a/b")).unwrap();
    fs::write(tmp.path().join("a/f.txt"), "x").unwrap();

    let noop = move_inner(tmp.path(), "a/f.txt", "a", false).unwrap();
    assert!(!noop.moved);
    assert_eq!(noop.from_path, "a/f.txt");
    assert_eq!(noop.to_path, "a/f.txt");

    assert!(move_inner(tmp.path(), "a", "a", false).is_err());
    assert!(move_inner(tmp.path(), "a", "a/b", false).is_err());
    assert!(move_inner(tmp.path(), "../outside", "a", false).is_err());
}

#[test]
fn move_conflict_requires_overwrite() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("dst")).unwrap();
    fs::write(tmp.path().join("a.txt"), "new").unwrap();
    fs::write(tmp.path().join("dst/a.txt"), "old").unwrap();

    let err = move_inner(tmp.path(), "a.txt", "dst", false).unwrap_err();
    assert_eq!(err.code_str(), Some("already_exists"));
    let rpc = err.to_rpc_error();
    assert_eq!(rpc.data.as_ref().unwrap()["code"], "already_exists");
    assert_eq!(rpc.data.as_ref().unwrap()["targetPath"], "dst/a.txt");
    assert_eq!(fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(), "old");

    let ok = move_inner(tmp.path(), "a.txt", "dst", true).unwrap();
    assert!(ok.moved);
    assert_eq!(fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(), "new");
    assert!(!tmp.path().join("a.txt").exists());
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(move_file_and_dir_within_workspace)'`
Expected: FAIL with `cannot find function 'move_inner'`.

- [ ] **Step 4: Implement `already_exists` error, `FsOp::Move`, `parse_op`, `owns`, and `move_inner` in `rpc/thread/fs.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`:
1. Import `ThreadFsMoveResult` from `crate::protocol`.
2. Extend `FsRpcError` with `target_path: Option<String>`, `conflicts: Option<Vec<String>>`, `is_dir: Option<bool>`, and constructors:
   - `already_exists(target_path: String, is_dir: bool)` -> `data: { "code": "already_exists", "targetPath": target_path, "isDir": is_dir }`
   - `already_exists_batch(conflicts: Vec<String>)` -> `data: { "code": "already_exists", "conflicts": conflicts }`
3. Add `"thread/fs/move"` to `owns()`, add `FsOp::Move { source_path: String, target_dir: String, overwrite: bool }`, parse in `parse_op` (`sourcePath` required string, `targetDir` optional string defaulting to `""`, `overwrite` optional bool defaulting to `false`), and wire in `run_op`.
4. Implement `move_inner(root: &Path, source_rel: &str, target_dir_rel: &str, overwrite: bool) -> Result<ThreadFsMoveResult, FsRpcError>`:
   - Resolve `source` via `resolve_confined_path(root, source_rel, false)` -> `(canonical_source, from_path)`.
   - Resolve `target_dir` via `resolve_confined_path(root, target_dir_rel, true)` -> `(canonical_target_dir, norm_target_dir)`. Verify `canonical_target_dir.is_dir()`.
   - Canonicalize `root` -> `canonical_root`.
   - Extract `file_name = canonical_source.file_name().and_then(|s| s.to_str())` (reject if missing).
   - Compute `to_path = if norm_target_dir.is_empty() { file_name.to_string() } else { format!("{norm_target_dir}/{file_name}") }`.
   - If `from_path == to_path`, return `Ok(ThreadFsMoveResult { from_path, to_path, moved: false })`.
   - If `canonical_source.is_dir() && (canonical_target_dir == canonical_source || canonical_target_dir.starts_with(&canonical_source))`, return `Err(FsRpcError::invalid("cannot move a folder into itself or a subfolder"))`.
   - `dest_abs = canonical_target_dir.join(file_name)`.
   - Check `std::fs::symlink_metadata(&dest_abs)`:
     - If `Ok(meta)`:
       - If `!overwrite`: return `Err(FsRpcError::already_exists(to_path, meta.is_dir()))`.
       - Verify `dest_abs.starts_with(&canonical_root) && dest_abs != canonical_root`.
       - Verify `!canonical_source.starts_with(&dest_abs)` (never remove an ancestor of source).
       - If `!meta.file_type().is_symlink() && meta.is_dir()` { `std::fs::remove_dir_all(&dest_abs)` } else { `std::fs::remove_file(&dest_abs)` }.
   - Call `std::fs::rename(&canonical_source, &dest_abs)`.
   - Return `Ok(ThreadFsMoveResult { from_path, to_path, moved: true })`.
5. Update `owns_matches_only_thread_fs_methods` test to include `"thread/fs/move"`.

- [ ] **Step 5: Run tests and regenerate TypeScript bindings**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::thread::fs) | test(owns_coverage)'
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server export_bindings
```
Expected: All PASS, `desktop/src/lib/generated/ThreadFsMoveResult.ts` generated.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt \
  desktop/src/lib/generated/ThreadFsMoveResult.ts
git commit -m "feat(app-server): add thread/fs/move RPC with overwrite conflict check"
```

---

### Task 2: Backend `thread/fs/importExternal` RPC (`Scope::Admin`) & Bindings

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
- Generated: `desktop/src/lib/generated/ThreadFsImportResult.ts`

**Interfaces:**
- Produces RPC `thread/fs/importExternal` (requires `Scope::Admin`):
  - Request: `{ threadId: string, sourcePaths: string[], targetDir: string, overwrite?: boolean }`
  - Response `ThreadFsImportResult`: `{ importedPaths: string[], skippedPaths: string[] }`
  - Conflict error (`-32602`): `data: { code: "already_exists", conflicts: string[] }`

- [ ] **Step 1: Add `ThreadFsImportResult` to `protocol_responses.rs` and update `thread_methods_baseline.txt`**

In `protocol_responses.rs`:

```rust
/// `thread/fs/importExternal` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsImportResult {
    pub imported_paths: Vec<String>,
    pub skipped_paths: Vec<String>,
}
```

Insert `thread/fs/importExternal` in `thread_methods_baseline.txt` right before `thread/fs/list`.

- [ ] **Step 2: Write failing unit tests for `import_external_inner` and `Scope::Admin` gating**

Add tests in `rpc/thread/fs.rs`:

```rust
#[test]
fn import_external_copies_files_and_dirs_preserving_source() {
    let ws = TempDir::new().unwrap();
    let ext = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("inbox")).unwrap();
    fs::write(ext.path().join("note.txt"), "external").unwrap();
    fs::create_dir_all(ext.path().join("bundle/nested")).unwrap();
    fs::write(ext.path().join("bundle/nested/a.md"), "# hi").unwrap();

    let res = import_external_inner(
        ws.path(),
        &[
            ext.path().join("note.txt").to_string_lossy().into_owned(),
            ext.path().join("bundle").to_string_lossy().into_owned(),
        ],
        "inbox",
        false,
    )
    .unwrap();

    assert_eq!(res.imported_paths, vec!["inbox/note.txt", "inbox/bundle"]);
    assert!(res.skipped_paths.is_empty());
    // Originals still exist (copy semantics)
    assert!(ext.path().join("note.txt").exists());
    assert!(ext.path().join("bundle/nested/a.md").exists());
    // Copies exist inside workspace
    assert_eq!(fs::read_to_string(ws.path().join("inbox/note.txt")).unwrap(), "external");
    assert_eq!(fs::read_to_string(ws.path().join("inbox/bundle/nested/a.md")).unwrap(), "# hi");
}

#[test]
fn import_external_conflict_prescan_is_atomic_and_overwrite_replaces() {
    let ws = TempDir::new().unwrap();
    let ext = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("dst")).unwrap();
    fs::write(ws.path().join("dst/b.txt"), "old-b").unwrap();
    fs::write(ext.path().join("a.txt"), "new-a").unwrap();
    fs::write(ext.path().join("b.txt"), "new-b").unwrap();

    let sources = vec![
        ext.path().join("a.txt").to_string_lossy().into_owned(),
        ext.path().join("b.txt").to_string_lossy().into_owned(),
    ];

    let err = import_external_inner(ws.path(), &sources, "dst", false).unwrap_err();
    assert_eq!(err.code_str(), Some("already_exists"));
    assert_eq!(err.to_rpc_error().data.as_ref().unwrap()["conflicts"], json!(["dst/b.txt"]));
    // Atomic pre-scan: a.txt was NOT copied before conflict was reported
    assert!(!ws.path().join("dst/a.txt").exists());
    assert_eq!(fs::read_to_string(ws.path().join("dst/b.txt")).unwrap(), "old-b");

    let ok = import_external_inner(ws.path(), &sources, "dst", true).unwrap();
    assert_eq!(ok.imported_paths, vec!["dst/a.txt", "dst/b.txt"]);
    assert_eq!(fs::read_to_string(ws.path().join("dst/b.txt")).unwrap(), "new-b");
}

#[test]
fn import_external_skips_same_file_and_rejects_ancestor_dir() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("sub")).unwrap();
    let existing = ws.path().join("sub/same.txt");
    fs::write(&existing, "keep").unwrap();

    let skipped = import_external_inner(
        ws.path(),
        &[existing.to_string_lossy().into_owned()],
        "sub",
        true,
    )
    .unwrap();
    assert!(skipped.imported_paths.is_empty());
    assert_eq!(skipped.skipped_paths, vec!["sub/same.txt"]);
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep");

    // Copying workspace root into its own subfolder must fail
    let err = import_external_inner(
        ws.path(),
        &[ws.path().to_string_lossy().into_owned()],
        "sub",
        false,
    );
    assert!(err.is_err());
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(import_external_)'`
Expected: FAIL with `cannot find function 'import_external_inner'`.

- [ ] **Step 4: Implement `import_external_inner`, `Scope::Admin` gate, and RPC dispatch**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`:
1. Add constants:
   ```rust
   pub(crate) const MAX_IMPORT_ENTRIES: usize = 10_000;
   pub(crate) const MAX_IMPORT_BYTES: u64 = 512 * 1024 * 1024;
   ```
2. Add `"thread/fs/importExternal"` to `owns()`, `FsOp::ImportExternal { source_paths: Vec<String>, target_dir: String, overwrite: bool }`, and `parse_op` (require non-empty `sourcePaths` array of non-empty strings, optional `targetDir` defaulting to `""`, optional `overwrite` defaulting to `false`).
3. In `handle()`, before calling `spawn_blocking`, if `matches!(op, FsOp::ImportExternal { .. })`, enforce `Scope::Admin`:
   ```rust
   if matches!(op, FsOp::ImportExternal { .. })
       && !state.require_scope(&id, crate::protocol::Scope::Admin).await?
   {
       return Ok(Flow::Continue);
   }
   ```
   (Verify `require_scope` signature against `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs:115-120`.)
4. Implement `import_external_inner(root, source_paths, target_dir_rel, overwrite)` with the two-phase pre-scan + recursive copy specified in spec §3.2:
   - Phase 1: validate absolute path, canonicalize source, reject special files, reject ancestor-into-descendant, detect duplicate basenames in the same batch, detect same-file no-op (`skipped_paths`), collect conflicts, and run a read-only walk counting entries (`<= MAX_IMPORT_ENTRIES`) and bytes (`<= MAX_IMPORT_BYTES`) while skipping nested symlinks. If `!conflicts.is_empty() && !overwrite`, return `Err(FsRpcError::already_exists_batch(conflicts))`.
   - Phase 2: remove conflicting targets inside `canonical_root` when `overwrite == true`, then copy files (`fs::copy`) and directories (recursive `create_dir_all` + `fs::copy`, skipping nested symlinks).
5. Add a test verifying `handle` rejects `thread/fs/importExternal` when client scope is `Scope::Observe` or `Scope::Control` (check how `rpc/fs.rs` tests `require_scope` and mirror that pattern).
6. Update `owns_matches_only_thread_fs_methods` to include `"thread/fs/importExternal"`.

- [ ] **Step 5: Run tests and regenerate bindings**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::thread::fs) | test(owns_coverage)'
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server export_bindings
```
Expected: All PASS, `desktop/src/lib/generated/ThreadFsImportResult.ts` generated.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt \
  desktop/src/lib/generated/ThreadFsImportResult.ts
git commit -m "feat(app-server): add admin-gated thread/fs/importExternal RPC"
```

---

### Task 3: Frontend `threadFs.ts` Client Wrappers & Pure `fileTreeDnd.ts` Helpers

**Files:**
- Modify: `desktop/src/lib/threadFs.ts`
- Modify: `desktop/src/lib/threadFs.test.ts`
- Create: `desktop/src/lib/fileTreeDnd.ts`
- Create: `desktop/src/lib/fileTreeDnd.test.ts`

**Interfaces:**
- Consumes: generated `ThreadFsMoveResult`, `ThreadFsImportResult`, `ThreadFsEntry`.
- Produces in `desktop/src/lib/threadFs.ts`:
  - `ThreadFsErrorCode` union including `"already_exists"`
  - `ThreadFsError` fields `targetPath?: string`, `conflicts?: string[]`, `isDir?: boolean`
  - `moveThreadFsEntry(call: RpcCall, threadId: string, sourcePath: string, targetDir: string, overwrite?: boolean): Promise<ThreadFsMoveResult>`
  - `importExternalFiles(call: RpcCall, threadId: string, sourcePaths: string[], targetDir: string, overwrite?: boolean): Promise<ThreadFsImportResult>`
- Produces in `desktop/src/lib/fileTreeDnd.ts`:
  - `parentDir(path: string): string`
  - `isValidMoveTarget(sourcePath: string, sourceIsDir: boolean, targetDir: string): boolean`
  - `resolveDropTargetDir(hitPath: string | null, hitIsDir: boolean): string`
  - `remapExpandedDirs(expanded: ReadonlySet<string>, fromPath: string, toPath: string): Set<string>`
  - `remapEntriesCache(entries: Record<string, ThreadFsEntry[]>, fromPath: string, toPath: string): Record<string, ThreadFsEntry[]>`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/fileTreeDnd.test.ts` and `desktop/src/lib/threadFs.test.ts`**

Create `desktop/src/lib/fileTreeDnd.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  isValidMoveTarget,
  parentDir,
  remapEntriesCache,
  remapExpandedDirs,
  resolveDropTargetDir,
} from "./fileTreeDnd";
import type { ThreadFsEntry } from "./generated/ThreadFsEntry";

describe("fileTreeDnd", () => {
  it("computes parentDir for root and nested paths", () => {
    expect(parentDir("")).toBe("");
    expect(parentDir("README.md")).toBe("");
    expect(parentDir("src/a.ts")).toBe("src");
    expect(parentDir("a/b/c.ts")).toBe("a/b");
  });

  it("resolves drop target dir like VS Code", () => {
    expect(resolveDropTargetDir(null, false)).toBe("");
    expect(resolveDropTargetDir("src", true)).toBe("src");
    expect(resolveDropTargetDir("src/app.ts", false)).toBe("src");
    expect(resolveDropTargetDir("README.md", false)).toBe("");
  });

  it("filters invalid move targets (same parent, self, descendant)", () => {
    expect(isValidMoveTarget("src/a.ts", false, "src")).toBe(false);
    expect(isValidMoveTarget("src/a.ts", false, "")).toBe(true);
    expect(isValidMoveTarget("src/a.ts", false, "lib")).toBe(true);
    expect(isValidMoveTarget("src", true, "")).toBe(false);
    expect(isValidMoveTarget("src", true, "src")).toBe(false);
    expect(isValidMoveTarget("src", true, "src/nested")).toBe(false);
    expect(isValidMoveTarget("src", true, "src2")).toBe(true);
  });

  it("remaps expandedDirs and entriesByDir when moving a directory", () => {
    const expanded = new Set(["src", "src/sub", "src2", "other"]);
    const nextExpanded = remapExpandedDirs(expanded, "src", "pkg/src");
    expect([...nextExpanded].sort()).toEqual(["other", "pkg/src", "pkg/src/sub", "src2"]);

    const entry = (path: string, isDir = false): ThreadFsEntry => ({
      name: path.split("/").pop() ?? path,
      path,
      isDir,
      size: isDir ? null : 1,
      modifiedMs: isDir ? null : 1,
    });
    const cache: Record<string, ThreadFsEntry[]> = {
      src: [entry("src/sub", true)],
      "src/sub": [entry("src/sub/a.ts")],
      other: [entry("other/b.ts")],
    };
    const nextCache = remapEntriesCache(cache, "src", "pkg/src");
    expect(Object.keys(nextCache).sort()).toEqual(["other", "pkg/src", "pkg/src/sub"]);
    expect(nextCache["pkg/src/sub"]?.[0]?.path).toBe("pkg/src/sub/a.ts");
  });
});
```

Add tests in `desktop/src/lib/threadFs.test.ts` verifying `moveThreadFsEntry`, `importExternalFiles`, and `ThreadFsError.from` parsing `already_exists` with both `targetPath`/`isDir` and `conflicts`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/fileTreeDnd.test.ts src/lib/threadFs.test.ts`
Expected: FAIL because `fileTreeDnd.ts` and new exports do not exist.

- [ ] **Step 3: Implement `desktop/src/lib/fileTreeDnd.ts` and update `desktop/src/lib/threadFs.ts`**

Create `desktop/src/lib/fileTreeDnd.ts`:

```ts
import type { ThreadFsEntry } from "./generated/ThreadFsEntry";

export function parentDir(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx < 0 ? "" : path.slice(0, idx);
}

export function resolveDropTargetDir(hitPath: string | null, hitIsDir: boolean): string {
  if (!hitPath) return "";
  return hitIsDir ? hitPath : parentDir(hitPath);
}

export function isValidMoveTarget(
  sourcePath: string,
  sourceIsDir: boolean,
  targetDir: string,
): boolean {
  if (!sourcePath) return false;
  if (parentDir(sourcePath) === targetDir) return false;
  if (sourceIsDir && (targetDir === sourcePath || targetDir.startsWith(`${sourcePath}/`))) {
    return false;
  }
  return true;
}

function remapPathPrefix(path: string, fromPath: string, toPath: string): string {
  if (path === fromPath) return toPath;
  if (path.startsWith(`${fromPath}/`)) return `${toPath}${path.slice(fromPath.length)}`;
  return path;
}

export function remapExpandedDirs(
  expanded: ReadonlySet<string>,
  fromPath: string,
  toPath: string,
): Set<string> {
  const next = new Set<string>();
  for (const dir of expanded) {
    next.add(remapPathPrefix(dir, fromPath, toPath));
  }
  return next;
}

export function remapEntriesCache(
  entries: Record<string, ThreadFsEntry[]>,
  fromPath: string,
  toPath: string,
): Record<string, ThreadFsEntry[]> {
  const next: Record<string, ThreadFsEntry[]> = {};
  for (const [dir, list] of Object.entries(entries)) {
    const mappedDir = remapPathPrefix(dir, fromPath, toPath);
    next[mappedDir] = list.map((item) => {
      const mappedPath = remapPathPrefix(item.path, fromPath, toPath);
      return mappedPath === item.path ? item : { ...item, path: mappedPath };
    });
  }
  return next;
}
```

In `desktop/src/lib/threadFs.ts`:
- Import `ThreadFsMoveResult` and `ThreadFsImportResult` from `./generated/...`.
- Add `"already_exists"` to `ThreadFsErrorCode`.
- Extend `ThreadFsError` with `targetPath?: string`, `conflicts?: string[]`, `isDir?: boolean`, parsed from `error.data` when `code === "already_exists"`.
- Export `moveThreadFsEntry` and `importExternalFiles` delegating to `callThreadFs`.

- [ ] **Step 4: Run tests**

Run: `cd desktop && npx vitest run src/lib/fileTreeDnd.test.ts src/lib/threadFs.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/fileTreeDnd.ts desktop/src/lib/fileTreeDnd.test.ts \
  desktop/src/lib/threadFs.ts desktop/src/lib/threadFs.test.ts
git commit -m "feat(desktop): add threadFs move/import clients and fileTreeDnd helpers"
```

---

### Task 4: Window-Level Multi-Target `DragDropRouter` & `DragDropContext`

**Files:**
- Modify: `desktop/src/hooks/useDragDropPaths.ts:36-48`
- Create: `desktop/src/lib/dragDropRouter.ts`
- Create: `desktop/src/lib/dragDropRouter.test.ts`
- Create: `desktop/src/contexts/DragDropContext.tsx`
- Modify: `desktop/src/App.tsx:2488-2494` (and provider wrap)

**Interfaces:**
- Consumes: `DragDropPayload`, `DragDropPosition`, `DragDropSubscribe` from `desktop/src/hooks/useDragDropPaths.ts`.
- Produces in `desktop/src/hooks/useDragDropPaths.ts`:
  - `toCssDropPosition(position: DragDropPosition, ratio?: number): DragDropPosition`
- Produces in `desktop/src/lib/dragDropRouter.ts`:
  - `DropTargetRegistration`: `{ id: string; getElement: () => HTMLElement | null; enabled?: () => boolean; onHover?: (cssPos: DragDropPosition) => void; onLeave?: () => void; onDrop: (paths: string[], cssPos: DragDropPosition) => void }`
  - `DragDropRouter`: `{ register(target: DropTargetRegistration): () => void; dispatch(event: DragDropPayload): void }`
  - `createDragDropRouter(getRatio?: () => number): DragDropRouter`
- Produces in `desktop/src/contexts/DragDropContext.tsx`:
  - `DragDropProvider({ subscribe, isRemote, children })`
  - `useDragDropTarget({ id, elementRef, enabled, onHover, onLeave, onDrop }): { active: boolean }`

- [ ] **Step 1: Write failing tests for `createDragDropRouter` in `desktop/src/lib/dragDropRouter.test.ts`**

```ts
import { describe, expect, it, vi } from "vitest";
import { createDragDropRouter } from "./dragDropRouter";

function box(left: number, top: number, width: number, height: number): HTMLElement {
  const el = document.createElement("div");
  el.getBoundingClientRect = () =>
    ({
      left,
      top,
      right: left + width,
      bottom: top + height,
      width,
      height,
      x: left,
      y: top,
      toJSON: () => ({}),
    }) as DOMRect;
  return el;
}

describe("createDragDropRouter", () => {
  it("routes hover, leave, and drop exclusively to the matching target", () => {
    const router = createDragDropRouter(() => 1);
    const aHover = vi.fn();
    const aLeave = vi.fn();
    const aDrop = vi.fn();
    const bHover = vi.fn();
    const bLeave = vi.fn();
    const bDrop = vi.fn();

    const elA = box(0, 0, 200, 200);
    const elB = box(300, 0, 200, 200);

    router.register({ id: "a", getElement: () => elA, onHover: aHover, onLeave: aLeave, onDrop: aDrop });
    router.register({ id: "b", getElement: () => elB, onHover: bHover, onLeave: bLeave, onDrop: bDrop });

    router.dispatch({ type: "over", position: { x: 50, y: 50 } });
    expect(aHover).toHaveBeenCalledWith({ x: 50, y: 50 });
    expect(bHover).not.toHaveBeenCalled();

    // Move to B -> A receives leave, B receives hover
    router.dispatch({ type: "over", position: { x: 350, y: 50 } });
    expect(aLeave).toHaveBeenCalledTimes(1);
    expect(bHover).toHaveBeenCalledWith({ x: 350, y: 50 });

    // Drop on B -> B receives paths + cssPos and leave cleanup
    router.dispatch({ type: "drop", paths: ["/tmp/x.txt"], position: { x: 350, y: 50 } });
    expect(bDrop).toHaveBeenCalledWith(["/tmp/x.txt"], { x: 350, y: 50 });
    expect(aDrop).not.toHaveBeenCalled();
    expect(bLeave).toHaveBeenCalledTimes(1);
  });

  it("scales coordinates using provided ratio (Windows DPR)", () => {
    const router = createDragDropRouter(() => 2);
    const onDrop = vi.fn();
    const el = box(100, 100, 100, 100);
    router.register({ id: "t", getElement: () => el, onDrop });

    router.dispatch({ type: "drop", paths: ["C:\\a.txt"], position: { x: 250, y: 250 } });
    expect(onDrop).toHaveBeenCalledWith(["C:\\a.txt"], { x: 125, y: 125 });
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/dragDropRouter.test.ts`
Expected: FAIL because `dragDropRouter.ts` does not exist.

- [ ] **Step 3: Export `toCssDropPosition` in `useDragDropPaths.ts`, implement `dragDropRouter.ts`, and create `DragDropContext.tsx`**

In `desktop/src/hooks/useDragDropPaths.ts`, extract and export:

```ts
export function toCssDropPosition(
  position: DragDropPosition,
  ratio: number = isWindows() ? (globalThis.devicePixelRatio || 1) : 1,
): DragDropPosition {
  const scale = ratio > 0 ? ratio : 1;
  return { x: position.x / scale, y: position.y / scale };
}
```
And have `dragHitsTarget` call `toCssDropPosition(position, ratio)`.

Implement `desktop/src/lib/dragDropRouter.ts` maintaining `targets: Map<string, DropTargetRegistration>` and `activeId: string | null`:
- On `enter`/`over`: convert via `toCssDropPosition(event.position, ratio)`, find the first enabled target whose `getBoundingClientRect()` contains `(x, y)` (left-closed, right-open). If `activeId` changed, call previous target's `onLeave?.()`. Update `activeId` and call matched target's `onHover?.(cssPos)`.
- On `leave`: if `activeId` is set, call `onLeave?.()` and set `activeId = null`.
- On `drop`: convert via `toCssDropPosition`, find hit target, clear `activeId` (calling `onLeave?.()` on previously active target), and if hit and `event.paths.length > 0`, call `hit.onDrop(event.paths, cssPos)`.
- On `unregister(id)`: if `activeId === id`, call `onLeave?.()` and clear `activeId`.

Implement `desktop/src/contexts/DragDropContext.tsx`:
- `DragDropProvider` holds a single `createDragDropRouter()` in a ref and subscribes once via `subscribe` when `!isRemote` (mirroring the exact `alive`/`unlisten`/`.catch(console.error)` cleanup pattern from `useDragDropPaths.ts`).
- `useDragDropTarget` registers with the context router (no-op if outside provider or `enabled === false`), stores latest callbacks in refs so registration stays stable, and returns `{ active }`.

- [ ] **Step 4: Wire `DragDropProvider` into `App.tsx`**

In `desktop/src/App.tsx`:
- Wrap the rendered workspace tree with `<DragDropProvider subscribe={subscribeDragDrop} isRemote={isRemoteClient()}>` (or hold the router in `App` and provide it via `DragDropContext.Provider` so `composerCardRef` inside `App` can register through the same router).
- Ensure `composerCardRef` still highlights identically (`dragDrop.active`) and drops paths into `dropPathsIntoDraft`.

- [ ] **Step 5: Run tests**

Run: `cd desktop && npx vitest run src/lib/dragDropRouter.test.ts src/hooks/useDragDropPaths.test.ts src/App.test.tsx`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/hooks/useDragDropPaths.ts desktop/src/lib/dragDropRouter.ts \
  desktop/src/lib/dragDropRouter.test.ts desktop/src/contexts/DragDropContext.tsx desktop/src/App.tsx
git commit -m "feat(desktop): add single-subscription multi-target DragDropRouter"
```

---

### Task 5: Open File Tab Path Remapping (`useWorkspaceTabs` + `FileTabView` Dirty Preservation)

**Files:**
- Modify: `desktop/src/hooks/useWorkspaceTabs.ts`
- Modify: `desktop/src/hooks/useWorkspaceTabs.test.ts`
- Modify: `desktop/src/components/files/FileTabView.tsx:264-325`
- Modify: `desktop/src/components/files/FileTabView.test.tsx`

**Interfaces:**
- Produces in `desktop/src/hooks/useWorkspaceTabs.ts`:
  - `remapFileTabPathsInState(state: ThreadWorkspaceState, fromPath: string, toPath: string): ThreadWorkspaceState`
  - `workspaceTabs.remapFileTabPaths(threadId: string, fromPath: string, toPath: string): void`
- Preserves unsaved `draft` in `FileTabView` when `path` changes on the same `threadId` while `dirty === true`.

- [ ] **Step 1: Write failing tests in `useWorkspaceTabs.test.ts` and `FileTabView.test.tsx`**

In `desktop/src/hooks/useWorkspaceTabs.test.ts`:

```ts
it("remaps single file tab and directory descendant file tabs on move", () => {
  let state = createInitialThreadWorkspaceState();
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
```

In `desktop/src/components/files/FileTabView.test.tsx`, add a test that loads `src/a.txt`, edits it so `dirty === true`, rerenders with `path="dst/a.txt"` (same `threadId`), and asserts:
1. The unsaved textarea content is preserved (not reset to disk content).
2. Clicking Save calls `thread/fs/writeText` with `path: "dst/a.txt"`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts src/components/files/FileTabView.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `remapFileTabPathsInState` / `remapFileTabPaths` and `FileTabView` dirty preservation**

In `desktop/src/hooks/useWorkspaceTabs.ts`:
- Add `remapFileTabPathsInState(state, fromPath, toPath)`: iterate `state.tabs`; for `tab.kind === "file"`, if `tab.path === fromPath` replace with `toPath`, else if `tab.path.startsWith(`${fromPath}/`)` replace prefix with `${toPath}/`, updating `title = basename(nextPath)`. Return original `state` if nothing changed.
- Expose `remapFileTabPaths(threadId, fromPath, toPath)` on `useWorkspaceTabs`.

In `desktop/src/components/files/FileTabView.tsx`:
- Track `lastThreadIdRef` and `dirtyRef` (kept in sync with `dirty`).
- In the `[threadId, path]` mode-reset effect and `[threadId, path, needsText, reloadToken]` load effect: if `lastThreadIdRef.current === threadId && dirtyRef.current` (same thread, same tab instance whose `path` updated while user has unsaved edits), skip resetting mode/draft and skip re-reading from disk so the user's unsaved `draft` is preserved and subsequent Save writes to the new `path`. Update `lastThreadIdRef.current = threadId`.

- [ ] **Step 4: Run tests**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts src/components/files/FileTabView.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useWorkspaceTabs.ts desktop/src/hooks/useWorkspaceTabs.test.ts \
  desktop/src/components/files/FileTabView.tsx desktop/src/components/files/FileTabView.test.tsx
git commit -m "feat(desktop): remap open file tabs on move and preserve dirty drafts"
```

---

### Task 6: `FileExplorerPane` Drag-and-Drop UX, Conflict Modal, i18n & `ThreadDetailPanel` Wiring

**Files:**
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/components/files/FileExplorerPane.tsx`
- Modify: `desktop/src/components/files/FileExplorerPane.test.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.tsx:601-607`

**Interfaces:**
- Consumes: `moveThreadFsEntry`, `importExternalFiles`, `ThreadFsError` from `threadFs.ts`; `fileTreeDnd.ts`; `useDragDropTarget` from `DragDropContext.tsx`; `Modal` from `desktop/src/ui/Modal.tsx`; `workspaceTabs.remapFileTabPaths`.
- Produces: `FileExplorerPaneProps` gains optional `onEntryMoved?: (fromPath: string, toPath: string) => void`.

- [ ] **Step 1: Add i18n keys in `en/shell.ts` and `zh/shell.ts`**

Add to `desktop/src/lib/i18n/messages/zh/shell.ts`:
```ts
  "app.files.overwrite.title": "目标已存在同名项",
  "app.files.overwrite.bodySingle": "目标位置已存在「{path}」，是否覆盖？",
  "app.files.overwrite.bodyMultiple": "以下 {count} 个目标路径已存在，是否全部覆盖？",
  "app.files.overwrite.more": "以及另外 {count} 项",
  "app.files.overwrite.confirm": "覆盖",
  "app.files.overwrite.cancel": "取消",
  "app.files.dnd.errorDismiss": "关闭错误提示",
```

Add matching English keys to `desktop/src/lib/i18n/messages/en/shell.ts`:
```ts
  "app.files.overwrite.title": "Replace existing items?",
  "app.files.overwrite.bodySingle": "\"{path}\" already exists at the destination. Replace it?",
  "app.files.overwrite.bodyMultiple": "{count} items already exist at the destination. Replace all?",
  "app.files.overwrite.more": "and {count} more",
  "app.files.overwrite.confirm": "Replace",
  "app.files.overwrite.cancel": "Cancel",
  "app.files.dnd.errorDismiss": "Dismiss error",
```

- [ ] **Step 2: Write failing tests in `desktop/src/components/files/FileExplorerPane.test.tsx`**

Add tests covering:
1. **Internal pointer move into folder**: `pointerdown` on `a.txt` -> `pointermove` (>4px) over `docs` folder row -> `pointerup` calls `thread/fs/move` with `{ threadId, sourcePath: "a.txt", targetDir: "docs", overwrite: false }`, invokes `onEntryMoved("a.txt", "docs/a.txt")`, expands `docs`, and refreshes affected dirs.
2. **Drop onto file row resolves to parent directory**: dragging `README.md` onto `docs/guide.md` moves to `targetDir: "docs"`; dragging `docs/guide.md` onto tree empty surface moves to `targetDir: ""`.
3. **Invalid targets ignored**: dragging `docs` onto `docs` or `docs/sub` or `docs/guide.md` onto `docs` does NOT call `thread/fs/move`.
4. **Escape cancels active drag**: pressing `Escape` mid-drag clears drag state and subsequent `pointerup` does NOT call `thread/fs/move`.
5. **600ms hover auto-expands collapsed folder**: using fake timers, hovering over collapsed `docs` for 600ms expands it and calls `thread/fs/list` for `docs`.
6. **Conflict modal overwrite retry**: backend rejects first `thread/fs/move` with `-32602` `{ code: "already_exists", targetPath: "docs/a.txt", isDir: false }` -> modal renders -> clicking Cancel closes without retry; repeating and clicking Replace retries with `overwrite: true`.
7. **External Finder drop via `DragDropProvider`**: dispatching `{ type: "drop", paths: ["/Users/me/pic.png"], position }` over `docs` row calls `thread/fs/importExternal` with `{ threadId, sourcePaths: ["/Users/me/pic.png"], targetDir: "docs", overwrite: false }`.

- [ ] **Step 3: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: FAIL on the new DnD tests.

- [ ] **Step 4: Implement DnD, auto-expand, overwrite modal, and error banner in `FileExplorerPane.tsx` and wire `ThreadDetailPanel.tsx`**

In `desktop/src/components/files/FileExplorerPane.tsx`:
1. Add `onEntryMoved?: (fromPath: string, toPath: string) => void` to `FileExplorerPaneProps`.
2. Add `treeContainerRef` (`data-fs-tree-surface="true"`) on the scrollable tree container.
3. Implement hit-testing helper `hitTestTreeAt(x, y)`:
   - Use `document.elementsFromPoint?.(x, y)` (with fallback to rect scan over `[data-fs-path]` buttons for jsdom where `elementsFromPoint` may be stubbed or absent).
   - Find the first `[data-fs-path]` button -> read `data-fs-path` and `data-fs-is-dir="true"`.
   - Call `resolveDropTargetDir(hitPath, hitIsDir)` to determine `targetDir`, plus `hoveredCollapsedDir` (when hovering a collapsed directory row).
4. Implement 600ms auto-expand timer ref: when `hoveredCollapsedDir` changes (and isn't the dragged source dir itself), clear prior timer and schedule `setTimeout(() => expandDir(dir), 600)`; clear on drag end / unmount.
5. Implement internal Pointer DnD:
   - `onPointerDown` on each row button: ignore if `e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey`; call `e.preventDefault()`; record `{ entry, startX, startY, pointerId }`.
   - Window `pointermove`: once `Math.hypot(dx, dy) >= 4`, activate drag (`draggingEntry`, `ghostPos`), compute `targetDir` via `hitTestTreeAt(e.clientX, e.clientY)`, validate with `isValidMoveTarget`, update `dropTargetDir` (`string | null`, where `""` = root, `null` = invalid/outside).
   - Window `keydown` (`Escape`) / `pointercancel`: cancel drag cleanly.
   - Window `pointerup`: if active drag and `dropTargetDir !== null`, execute `runMove(sourcePath, dropTargetDir, false)`.
6. Register external drop target via `useDragDropTarget({ id: "file-explorer", elementRef: treeContainerRef, enabled: !noWorkspace && !error, onHover, onLeave, onDrop })`:
   - `onHover(cssPos)`: resolve `targetDir` and `hoveredCollapsedDir` via `hitTestTreeAt(cssPos.x, cssPos.y)`, set `dropTargetDir`.
   - `onLeave()`: clear `dropTargetDir` and auto-expand timer.
   - `onDrop(paths, cssPos)`: resolve `targetDir` and execute `runImport(paths, targetDir, false)`.
7. Implement `runMove` & `runImport`:
   - On `ThreadFsError` with `code === "already_exists"`, store `pendingConflict: { kind: "move", ... } | { kind: "import", ... }` with `paths: string[]` to open the `Modal`.
   - On other errors, set `actionError` (rendered as a dismissible banner below the toolbar).
   - On success:
     - For move: if `res.moved`, call `onEntryMoved?.(res.fromPath, res.toPath)`; if source was a directory, remap `expandedDirs` and `entriesByDir` via `remapExpandedDirs` / `remapEntriesCache`; ensure `targetDir` (if non-empty) is expanded; reload `parentDir(res.fromPath)` and `targetDir`.
     - For import: ensure `targetDir` (if non-empty) is expanded; reload `targetDir`.
8. Render drop highlight attributes (`data-fs-drop-target="true"` on target folder row, `data-fs-drop-root="true"` on tree container when `dropTargetDir === ""`), floating drag ghost pill (`pointer-events-none fixed z-50`), dismissible `actionError` banner, and overwrite confirmation `Modal`.

In `desktop/src/components/ThreadDetailPanel.tsx:601-606`:
- Pass `onEntryMoved={(fromPath, toPath) => workspaceTabs.remapFileTabPaths(threadId, fromPath, toPath)}` to `<FileExplorerPane />`.

- [ ] **Step 5: Run frontend tests and typecheck**

Run: `cd desktop && npm test && npm run typecheck`
Expected: All Vitest suites and TypeScript check PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/i18n/messages/en/shell.ts desktop/src/lib/i18n/messages/zh/shell.ts \
  desktop/src/components/files/FileExplorerPane.tsx desktop/src/components/files/FileExplorerPane.test.tsx \
  desktop/src/components/ThreadDetailPanel.tsx
git commit -m "feat(desktop): support VS Code-style drag-and-drop in FileExplorerPane"
```

---

### Task 7: Final Verification & CI Gates

**Files:**
- Verify all modified files across `yi-agent-rs/` and `desktop/`.

- [ ] **Step 1: Verify Rust formatting, bindings, and CI gates**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just bindings-check && just ci-fast
```
Expected: All PASS with zero binding drift.

- [ ] **Step 2: Verify desktop tests, typecheck, and build**

Run:
```bash
cd desktop && npm run typecheck && npm test
```
Expected: All PASS.

- [ ] **Step 3: Check git status and final CI before merge**

Run `git status` to ensure no stray untracked files, and run `cd yi-agent-rs && just ci` prior to merge per `CLAUDE.md`.
