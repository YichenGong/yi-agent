# Right Sidebar Browser-Style Workspace & Project File Explorer Design

- **Date**: 2026-12-28
- **Status**: Draft (Pending User Review)
- **Scope**: Desktop right sidebar (`ThreadDetailPanel`) overhaul into a browser-style multi-tab workspace with a clean New Tab launcher, plus a thread-scoped project file explorer, previewer (Markdown / code / image / PDF), and lightweight text editor backed by `yi-agent-app-server` JSON-RPC.

---

## 1. Goals & Non-Goals

### Goals
1. Transform the right sidebar from a fixed-tab inspector into a clean, supportive browser-style workspace.
2. Opening the right sidebar initially presents a clean **New Tab launcher** with large cards for available capabilities (Files, Subagents, Processes, Git Diff if enabled, Inference Telemetry if enabled, Live Preview if enabled).
3. Clicking a card navigates into that capability as a top-bar tab (browser-like tab strip with `+` to open a New Tab launcher and per-tab close buttons).
4. Add a **Files** capability scoped to the active thread's project directory (`cwd`):
   - Browse the project directory tree (lazy-loaded, filterable, hidden-files toggle, refresh).
   - Opening a file spawns (or focuses) a dedicated file tab in the top tab bar alongside other tabs.
   - Render **Markdown** beautifully by default (reusing `MarkdownText`) with a one-click toggle to source editing.
   - View **code / plain text** with syntax highlighting and line numbers, with an edit mode and explicit save (`Cmd+S` / Save button, dirty indicator, conflict protection).
   - Render **images** (`.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`, `.svg`) with zoom controls and transparency grid; SVG also allows toggling to source view/edit.
   - Render **PDFs** (`.pdf`) via `pdfjs-dist` onto `<canvas>` with page navigation and zoom controls.
5. Maintain per-thread tab state in memory so switching threads restores each thread's open tabs.
6. Route all file operations through `yi-agent-app-server` JSON-RPC (`thread/fs/*`) so local desktop and remote SSH sessions work identically without widening Tauri capabilities (`tauri-plugin-fs` is not added).

### Non-Goals
- Directory tree mutations (create file/folder, rename, delete, drag-and-drop move).
- Heavyweight IDE editor (CodeMirror / Monaco, multi-cursor, LSP autocomplete, in-file regex replace).
- Persisting open tabs across full application restarts.
- Binary editing or rendering arbitrary non-image/non-PDF binary formats (such files gracefully fall back to a metadata card with "Reveal in file manager").

---

## 2. User Experience & Interaction Model

### 2.1 Browser-Style Tab Strip
- **Header layout**:
  - Left/main area: horizontally scrollable tab strip. Each tab displays a small icon, title (for files: basename, with relative path on hover tooltip), optional unsaved dirty dot, and a close `×` button.
  - Immediately after the last tab: a `+` button that opens and activates a new launcher tab (`new_tab`).
  - Far right of the header: the panel collapse/close button (`×`), which hides the right sidebar (`setPanelOpen(false)`) **without** destroying the thread's open tabs. Re-opening the sidebar restores the exact tab set.
- **Panel width**:
  - Reuse `desktop/src/lib/panelWidth.ts`, increasing the maximum draggable width from `720px` to `960px` (clamped dynamically to at most `60%` of viewport width) so Markdown, code, and PDFs have comfortable reading room.

### 2.2 Clean New Tab Launcher (`WorkspaceNewTab`)
- **Initial state**: When a thread opens the right sidebar for the first time, its tab list starts with a single `new_tab` tab displaying the launcher.
- **Layout**: Centered, generous whitespace, responsive 2-column grid of large rounded cards (collapsing to 1 column when narrow). Subtle hover elevation and smooth content transition when entering a destination.
- **Cards**:
  1. **Files** (`files`): Browse, preview, and edit files in the current project.
  2. **Subagents** (`subagents`): Inspect subagent tasks and execution traces.
  3. **Processes** (`processes`): Monitor and manage managed background processes.
  4. **Git Diff** (`diff`): View session git changes (shown when Git Diff feature is present/enabled).
  5. **Inference** (`inference`): Inspect live model telemetry (gated by existing `inference_telemetry_enabled` preference).
  6. **Live Preview** (`preview`): Interactive live preview sandbox (gated by existing `live_preview` experimental flag).
- **Navigation & singleton deduplication**:
  - Clicking a singleton card (`files`, `subagents`, `processes`, `diff`, `inference`, `preview`) from a `new_tab`:
    - If that singleton tab is **not open** in the current thread: replace the current `new_tab` in-place with that singleton tab.
    - If that singleton tab **is already open**: activate the existing tab and remove the redundant `new_tab` (provided at least one tab remains).
  - Clicking a file in the **Files** tree:
    - If a `file` tab for the same normalized relative path is **already open**: activate it.
    - Otherwise: append a new `file` tab (with `path` and `title = basename`) and activate it.
- **Closing tabs**:
  - Closing a non-active tab keeps the current active tab unchanged.
  - Closing the active tab activates the nearest neighbor (right neighbor if present, else left neighbor).
  - Closing the **last** remaining tab replaces it with a fresh `new_tab` launcher (never collapses the sidebar).
  - Closing a `file` tab with unsaved changes prompts a lightweight inline/modal confirmation: **Save**, **Discard**, or **Cancel**.

### 2.3 Per-Thread Tab Memory & Existing Programmatic Triggers
- Each `threadId` owns an independent in-memory `ThreadWorkspaceState` (`{ tabs: WorkspaceTab[], activeTabId: string }`), managed by a dedicated `useWorkspaceTabs` hook.
- Switching threads immediately displays the target thread's tabs (or initializes `[new_tab]` if unseen).
- Existing programmatic entrypoints remain seamlessly supported:
  - `openSubagentTask`: opens panel, focuses or creates `subagents` tab, and opens the requested trace.
  - `openInferenceTab`: opens panel, focuses or creates `inference` tab.
  - `ui/gitDiff/focus` notification: opens panel, focuses or creates `diff` tab.
- **Live Preview keep-alive**: While a `preview` tab exists in the active thread's `tabs`, switching to another tab hides `LivePreviewPanel` via CSS (`hidden`) rather than unmounting it so its `<iframe>` state survives; explicitly closing the `preview` tab unmounts it.

---

## 3. File Explorer, Previewers & Editor

### 3.1 File Explorer Tab (`FileExplorerPane`)
- **Toolbar**:
  - Workspace directory name (tooltip shows full resolved root path).
  - Filter input (client-side case-insensitive substring match against loaded entries; matches parent folders if any loaded descendant matches).
  - Toggle button for hidden files (`.`-prefixed entries; default `false`).
  - Refresh button (clears directory cache and reloads expanded directories).
- **Tree behavior**:
  - Lazy-loaded: initially calls `thread/fs/list` for `path: ""`. Expanding a directory fetches its immediate children once and caches them until refresh or hidden-toggle change.
  - Sorting: directories first, then files; case-insensitive alphabetical (matching backend sort).
  - Heavy directories (`.git`, `node_modules`, `target`) are never auto-expanded; users can still manually click to expand them if desired.
  - File rows display a type-specific inline SVG icon (folder, markdown, code, image, pdf, generic), name, and subtle file size.
  - Empty/error states: clearly explain when a thread has no valid working directory or when listing fails, with a Retry action.

### 3.2 File Tab Shell (`FileTabView`)
Every `file` tab renders a unified shell:
- **Top file toolbar**:
  - Relative path breadcrumb (compact, scrollable/ellipsized) + file size metadata.
  - Type-specific mode controls (e.g., `Preview / Source`, `Edit / Save / Cancel`, zoom controls, page controls).
  - Reload button (with confirmation if dirty).
- **External modification conflict banner**:
  - If `thread/fs/writeText` returns a conflict error because the file was modified externally (e.g., by the agent) since it was loaded, display an inline non-destructive banner with **Reload Latest** and **Overwrite Anyway** actions.
- **Type dispatch** (by lowercased file extension, with backend binary detection as safety net):
  - Markdown: `.md`, `.markdown`, `.mdx`
  - Image: `.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`, `.svg`
  - PDF: `.pdf`
  - Code / Text: all other extensions attempted via `thread/fs/readText`; if backend returns `binary_file` or `file_too_large`, show the fallback card.

### 3.3 Markdown View (`MarkdownFileView`)
- **Default mode**: Rendered preview reusing `desktop/src/components/MarkdownText.tsx` (GFM tables, task lists, LaTeX via `remark-math` + `rehype-katex`, syntax-highlighted fenced blocks via `rehype-highlight`, external links via `@tauri-apps/plugin-opener`).
- **Source toggle**: Toolbar segmented control `Preview | Source`.
  - Switching to `Source` displays the lightweight monospace editor with the current text buffer.
  - Switching back to `Preview` renders the in-memory buffer immediately (even before saving) so edits can be previewed live.
  - Supports `Cmd+S` / `Ctrl+S` and explicit Save button; sets tab `dirty` state whenever `buffer !== savedContent`.

### 3.4 Code & Text View (`CodeFileView`)
- **Default mode**: Read-only syntax-highlighted view using `highlight.js` (language mapped from extension, falling back to plain text) with line numbers and an optional word-wrap toggle.
- **Edit mode**:
  - Clicking **Edit** (or double-clicking the code area) switches to a clean monospace `<textarea>` with:
    - `Tab` key inserting 2 spaces (preventing focus escape),
    - `Cmd+S` / `Ctrl+S` to save,
    - **Save** and **Revert** buttons in the toolbar,
    - Tab dirty indicator dot while unsaved.

### 3.5 Image View (`ImageFileView`)
- Loads bytes via `thread/fs/readBinary` chunked base64 transfer and creates a `Blob` object URL (revoked on unmount/path change).
- Renders on a subtle checkerboard background so transparent PNG/WebP/SVG edges are clearly visible.
- Toolbar controls: **Fit**, **100%**, **-**, **+**, current zoom percentage, and natural pixel dimensions (`W × H`).
- **SVG special case**: Rendered inside `<img src={blobUrl}>` (never injected as raw inline SVG DOM, preventing script execution); toolbar additionally provides a `Preview | Source` toggle to inspect/edit SVG XML via `readText`/`writeText`.

### 3.6 PDF View (`PdfFileView`)
- Uses `pdfjs-dist` with its worker bundled locally via Vite (`?url` import) — zero external CDN dependency, fully compliant with existing strict Tauri CSP (`object-src 'none'`, `frame-src localhost`).
- Fetches PDF bytes via `thread/fs/readBinary`, constructs a `Uint8Array`, and passes it to `pdfjsLib.getDocument({ data })`.
- Renders pages onto `<canvas>` scaled by `window.devicePixelRatio` for crisp Retina display.
- Continuous vertical scroll container with `IntersectionObserver`-driven lazy page rendering (placeholder boxes preserve scroll height; visible pages + 1-page buffer render to canvas).
- Toolbar controls: previous/next page, editable page number (`1 / N`), zoom (`Fit Width`, `-`, `+`, percentage).

### 3.7 Fallback Card (Unsupported Binary / Oversized File)
- Displays file name, relative path, human-readable size, and reason (e.g., "Binary file cannot be edited as text" or "File exceeds the 2 MiB text preview limit").
- Provides a **Reveal in File Manager** button (using existing `@tauri-apps/plugin-opener` `revealItemInDir` when running on a local desktop session).

---

## 4. Backend RPC Contract & Security (`yi-agent-app-server`)

### 4.1 New RPC Methods (`thread/fs/*`)
Add a new submodule `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`, registered under the `thread` domain, with strongly-typed request/response structs exported via `ts-rs` to `desktop/src/lib/generated/`.

All four methods resolve the authoritative project root from `threadId` via the server's existing thread metadata (`resolve_thread_cwd`), never trusting a client-supplied root path.

#### `thread/fs/list`
- **Params**: `{ threadId: string, path?: string, includeHidden?: boolean }`
  - `path`: relative path within thread `cwd` (`""` or `"."` for root).
  - `includeHidden`: default `false`.
- **Result**:
  ```ts
  {
    root: string;
    path: string; // normalized relative path, "" for root
    entries: Array<{
      name: string;
      path: string; // normalized relative path with '/' separators
      isDir: boolean;
      size: number | null;
      modifiedMs: number | null;
    }>;
  }
  ```
- **Behavior**: Single-level listing, directories first then case-insensitive name sort. Skips symlinks whose canonical target escapes `root`.

#### `thread/fs/readText`
- **Params**: `{ threadId: string, path: string }`
- **Result**:
  ```ts
  {
    path: string;
    content: string;
    size: number;
    modifiedMs: number;
  }
  ```
- **Limits & Errors**:
  - Max file size: **2 MiB** (`2 * 1024 * 1024` bytes). Exceeding returns JSON-RPC error with structured data `{ code: "file_too_large", size, maxBytes }`.
  - Rejects non-regular files (FIFO/socket/device) to prevent blocking.
  - Binary detection: rejects bytes containing NUL (`0x00`) or invalid UTF-8 with `{ code: "binary_file", size }`.

#### `thread/fs/writeText`
- **Params**: `{ threadId: string, path: string, content: string, expectedModifiedMs?: number }`
- **Result**:
  ```ts
  {
    path: string;
    size: number;
    modifiedMs: number;
  }
  ```
- **Limits & Behavior**:
  - Max content size: **2 MiB**.
  - Target must already exist as a regular file inside canonical `root` (does not create arbitrary new files or follow symlinks outside `root`).
  - **Optimistic concurrency**: If `expectedModifiedMs` is provided and differs from the current file's mtime (in ms), returns JSON-RPC error `{ code: "conflict", currentModifiedMs }` without writing.
  - **Atomic write**: Writes to a sibling temporary file in the same directory and renames over the target (preserving permissions where supported) to prevent partial writes.

#### `thread/fs/readBinary`
- **Params**: `{ threadId: string, path: string, offset?: number, maxBytes?: number }`
- **Result**:
  ```ts
  {
    path: string;
    mime: string; // e.g. "image/png", "image/svg+xml", "application/pdf"
    totalBytes: number;
    offset: number;
    dataBase64: string;
    eof: boolean;
  }
  ```
- **Limits & Behavior**:
  - Max total file size: **32 MiB**; max chunk size: **256 KiB** (reusing the proven chunked base64 pattern from `rpc/image.rs`).
  - MIME allowlist validated via magic bytes (PNG, JPEG, GIF, WebP, PDF) plus `.svg` UTF-8 XML check for `image/svg+xml`. Rejects unsupported binary types with `{ code: "unsupported_binary", size }`.

### 4.2 Path Sandboxing Helper
Extract a shared path-confinement helper (reusable by both `rpc/image.rs` and `rpc/thread/fs.rs`):
1. Reject absolute paths, Windows drive/UNC prefixes, NUL bytes, and `..` path components before touching disk.
2. Canonicalize `root` and the joined target path; assert `canonical_target.starts_with(&canonical_root)`.
3. Verify `fs::symlink_metadata` / `fs::metadata` is a regular file (for read/write) or directory (for list), preventing FIFO/device hangs.

---

## 5. Frontend Architecture & Module Boundaries

| File | Responsibility |
|---|---|
| `desktop/src/hooks/useWorkspaceTabs.ts` | Per-thread tab store (`Map<threadId, ThreadWorkspaceState>`), tab open/focus/close/replace/dirty transitions, singleton deduplication. Pure state logic, unit-tested independently. |
| `desktop/src/components/ThreadDetailPanel.tsx` | Refactored container: browser-style tab strip (`+` button, scrollable tabs, dirty dot, close button, panel collapse), resize handle, and active tab dispatcher. |
| `desktop/src/components/WorkspaceNewTab.tsx` | Clean launcher grid with large cards, inline SVG icons, short descriptions, and capability gating. |
| `desktop/src/lib/threadFs.ts` | Typed RPC client wrappers for `thread/fs/{list,readText,writeText,readBinary}` (including chunked binary reassembly and cancellation via `AbortSignal`) plus extension-to-viewer classification. |
| `desktop/src/components/files/FileExplorerPane.tsx` | Lazy project directory tree with filter, hidden-file toggle, refresh, and file-open callback. |
| `desktop/src/components/files/FileTabView.tsx` | File tab container: loading/error/fallback states, toolbar, dirty state propagation, conflict banner, save/reload orchestration. |
| `desktop/src/components/files/MarkdownFileView.tsx` | Default `MarkdownText` preview + `Preview / Source` toggle with editable buffer. |
| `desktop/src/components/files/CodeFileView.tsx` | `highlight.js` read-only view with line numbers + lightweight `<textarea>` edit mode (`Tab` indent, `Cmd+S`). |
| `desktop/src/components/files/ImageFileView.tsx` | Chunked image viewer with checkerboard backdrop, zoom toolbar, natural dimensions, and SVG source toggle. |
| `desktop/src/components/files/PdfFileView.tsx` | `pdfjs-dist` local-worker canvas renderer with lazy vertical scrolling, page navigation, and zoom controls. |
| `desktop/src/lib/i18n/messages/{en,zh}/shell.ts` | Localized strings for launcher cards, tab tooltips, file explorer, viewers, editor actions, and conflict prompts. |

---

## 6. Verification & Testing Plan

### Backend (Rust)
- Unit & integration tests in `yi-agent-app-server`:
  - `thread/fs/list`: root listing, nested listing, hidden filter, sorting, symlink-outside-root exclusion.
  - `thread/fs/readText`: normal UTF-8 read, `> 2 MiB` `file_too_large`, binary NUL `binary_file`, path traversal (`../`, absolute path, symlink escape) rejection.
  - `thread/fs/writeText`: normal atomic write + updated `modifiedMs`, `expectedModifiedMs` mismatch returns `conflict` without mutating disk, symlink-outside-root rejected.
  - `thread/fs/readBinary`: PNG/PDF magic-byte detection, SVG support, multi-chunk reassembly to exact original bytes, `> 32 MiB` rejection, unsupported binary rejection.
- Run `just bindings-check` to ensure TypeScript bindings in `desktop/src/lib/generated/` stay in sync.

### Frontend (Vitest + TypeScript)
- `useWorkspaceTabs` unit tests: initial `new_tab`, singleton replacement vs focus, multi-file tabs, closing active/last tab returns to `new_tab`, per-thread isolation, dirty flag updates.
- `threadFs` unit tests: extension classification, chunked binary reassembly, abort handling.
- Component tests for `WorkspaceNewTab`, `FileExplorerPane` (lazy expand, filter, hidden toggle), `MarkdownFileView` (preview default, live preview of unsaved edits, save), `CodeFileView` (highlight + edit + `Cmd+S` + conflict banner), and `ImageFileView` / `PdfFileView` (mocked RPC/pdfjs).
- `npm run build` and `tsc --noEmit` green in `desktop/`.

### Visual Verification
- Use the `ui-screenshot` skill to capture and inspect light & dark themes across:
  - Right sidebar initial New Tab launcher,
  - Multi-tab bar (Files + Subagents + Markdown + Code + Image/PDF + dirty dot),
  - Markdown preview & source modes,
  - Code view & edit modes,
  - Image & PDF viewers.
