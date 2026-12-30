# Workspace Document Hyperlinks & Right-Sidebar Viewer Design

**Date:** 2026-12-30
**Status:** Approved for implementation

## 1. Problem & Goal

When the model produces or references workspace documents (such as Specs, Plans, Markdown docs, or source code files) in chat messages, those paths currently render as inert plain text (`<span>` for non-`http(s)` markdown links) or plain `<code>` spans. Users have to manually open the right sidebar, locate the file in the tree, and click it. Furthermore, the right-sidebar file explorer (`FileExplorerPane`) currently hides dot-prefixed directories (such as `.worktrees/` and `.yi-agent/`) by default, making worktree documents hard to discover.

**Goal:** Turn verified workspace file references in assistant Markdown (both standard Markdown links `[label](path)` and inline code `` `path` ``) into clickable hyperlinks that immediately open the file in the right-sidebar workspace (`ThreadDetailPanel` / `FileTabView`), with:

1. **Zero false-positive dead links** via backend batched existence verification (`thread/fs/statBatch`).
2. **Bidirectional worktree path mapping** between the main repository and `.worktrees/` (supporting both user `.worktrees/<branch>` and driver `.worktrees/kanban/<slug>` / `.worktrees/kanban-merge/<slug>`).
3. **Live refresh of already-open clean tabs** when clicking a link again or when a turn finishes, so iterative Spec/Plan editing never shows stale content.
4. **Line-number navigation** (`path:line`) for code files in `CodeFileView`.
5. **Dot-prefixed directories visible by default** in `FileExplorerPane` with persistent user toggle.

## 2. Scope & Non-Goals

### In Scope
- Backend RPC `thread/fs/statBatch` in `yi-agent-app-server` with sandboxed resolution and `.worktrees/` bidirectional mapping, plus ts-rs generated TypeScript bindings.
- Frontend pure path parser/normalizer (`desktop/src/lib/workspaceFileLink.ts`) supporting Markdown links, inline code, `file://`, `workspaceRoot`-prefixed absolute paths, `baseDir` relative paths, `#anchor`, and `:line(:col)`.
- Frontend per-thread batched existence store (`desktop/src/lib/workspaceFileStat.ts`) with 150ms debounce batching, 64-path chunking, in-flight deduplication, 30s TTL, and turn-completion invalidation of `missing` entries.
- Lightweight `WorkspaceFileOpenerContext` (`desktop/src/contexts/WorkspaceFileOpenerContext.tsx`) wired in `MainLayout` (desktop only; disabled on `isMobile`).
- `MarkdownText` enhancements: custom `urlTransform` preserving `file:` and `filename:line`, clickable verified file links and inline code paths, and `baseDir` propagation from `MarkdownFileView` so relative links inside an opened Spec/Plan also open in the right sidebar.
- `useWorkspaceTabs` + `FileTabView` + `CodeFileView` enhancements: silent reload for already-open non-dirty file tabs on re-open / turn completion, plus `:line` scroll-and-highlight in `CodeFileView`.
- `FileExplorerPane`: default `includeHidden` to `true`, persist toggle to `localStorage`, and subtly dim dot-prefixed entries.
- Lightweight prompt/skill guidance encouraging Markdown links `[title](relative/path.md)` when delivering workspace documents.

### Out of Scope
- `KanbanCardDrawer` Spec/Plan path buttons (kanban view does not host `ThreadDetailPanel`).
- Paths outside the thread's `cwd` sandbox (e.g., `~/.yi-agent/...` or external git worktrees outside the repo root).
- Auto-linking bare paths in plain prose outside Markdown links and inline code backticks.
- Mobile right-sidebar drawer creation (`MainLayout` does not render `ThreadDetailPanel` when `isMobile` is true; mobile degrades to inert text with zero dead links).

## 3. Architecture & Detailed Design

### 3.1 Backend RPC: `thread/fs/statBatch`

**Files:**
- `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
- Generated TS types in `desktop/src/lib/generated/`

**Request params:**
```json
{
  "threadId": "string",
  "paths": ["string"],
  "preferredWorktree": "string (optional)"
}
```
- `paths`: required array of strings, max length `64` (`MAX_STAT_BATCH_PATHS = 64`). Empty array returns `{ entries: [] }`. Length > 64 or non-string elements return `RpcError::invalid_params`.
- `preferredWorktree`: optional relative path under `.worktrees/` (e.g. `.worktrees/feat-x` or `.worktrees/kanban/my-card`). If invalid or escaping `cwd`, ignore it silently rather than failing the batch.

**Response types (exported via `ts-rs`):**
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub enum ThreadFsStatKind {
    File,
    Dir,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsStatEntry {
    pub path: String,
    pub kind: ThreadFsStatKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resolved_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsStatBatchResult {
    pub entries: Vec<ThreadFsStatEntry>,
}
```

**Sandbox & Bidirectional Worktree Mapping Rules:**
Every single candidate path is validated with the existing `resolve_confined_path(root, rel, false)` so NUL bytes, absolute paths, `..` traversal, Windows prefixes, and symlink escapes outside `cwd` are strictly rejected and yield `kind: "missing"` (never failing the whole RPC).

Worktree root discovery (no `git` subprocess):
- If `<cwd>/.worktrees` is a directory, inspect subdirectories at depth 1 (`.worktrees/<name>`) and depth 2 (`.worktrees/<ns>/<slug>`).
- A directory is treated as a worktree root if it contains a `.git` file (`<dir>/.git` exists and is a file). Depth 1 directories that are themselves worktree roots are not descended into for depth 2.
- Cap discovered worktree roots to `64` to keep stat latency bounded.

For each requested `path`:
1. **If `preferredWorktree` is provided and `path` does not start with `.worktrees/`:**
   - First probe `<preferredWorktree>/<path>`. If it resolves to a regular file, return `kind: File, resolved_path: Some("<preferredWorktree>/<path>")`.
   - Otherwise continue to step 2.
2. **Direct probe at `<cwd>/<path>`:**
   - If `resolve_confined_path` succeeds and `metadata.is_file()`, return `kind: File, resolved_path: None`.
   - If `metadata.is_dir()`, return `kind: Dir, resolved_path: None`.
3. **Fallback A (repo-relative path missing in main → probe `.worktrees/`):**
   - If `path` does not start with `.worktrees/`, probe `<wt>/<path>` across discovered worktree roots.
   - Among all regular-file hits, pick the one with the latest `modified()` timestamp (tie-break lexicographically by worktree path).
   - Return `kind: File, resolved_path: Some("<wt>/<path>")`.
4. **Fallback B (`.worktrees/...` path missing after worktree removal → probe main):**
   - If `path` starts with `.worktrees/`, strip `.worktrees/<seg1>/` (1-level user worktree) and, if that misses, strip `.worktrees/<seg1>/<seg2>/` (2-level driver worktree such as `.worktrees/kanban/<slug>/`).
   - Probe the stripped subpath in `<cwd>`. If it resolves to a regular file, return `kind: File, resolved_path: Some("<stripped>")`.
5. **Otherwise:** return `kind: Missing, resolved_path: None`.

### 3.2 Frontend Path Parsing & Normalization (`desktop/src/lib/workspaceFileLink.ts`)

Pure, DOM-free module exporting:
```ts
export interface ParsedWorkspaceFileRef {
  /** Normalized relative path (POSIX `/` separated, no leading `./` or `/`). */
  relPath: string;
  /** Optional 1-based line number extracted from `:line` or `:line:col`. */
  line?: number;
}
```

- **`parseMarkdownFileHref(rawHref: string, opts: { workspaceRoot: string | null; baseDir?: string }): ParsedWorkspaceFileRef | null`**
  - Rejects `http://`, `https://`, `mailto:`, `javascript:`, `data:`, `vbscript:`, `#only-anchor`, and empty strings.
  - Handles `file://` URLs by stripping `file://` (and `localhost` if present) and percent-decoding, then requiring the resulting absolute path to lie inside `workspaceRoot`.
  - Handles bare absolute paths (`/Users/...`) by requiring prefix match against `workspaceRoot` (on path boundary `/`).
  - Handles relative paths (`docs/foo.md`, `./bar.md`, `../baz.ts`): strips `#anchor` first, then strips trailing `:line` or `:line:col` (where `line >= 1`), percent-decodes safely, resolves lexically against `baseDir` (default `""`), and rejects any path whose `..` escapes above root.
- **`parseInlineCodeFileRef(rawText: string, opts: { workspaceRoot: string | null; baseDir?: string }): ParsedWorkspaceFileRef | null`**
  - Fast rejection: empty, length > 260, contains whitespace or shell/syntax chars (`| & ; $ < > * ? ( ) { } = [ ] " ' \``), starts with `-` or `@` (npm scopes like `@tauri-apps/plugin-opener`), starts with `http://` or `https://`.
  - Strips optional trailing `:line` or `:line:col` before shape checks.
  - Shape check: either contains `/` (and is not a pure date/ratio like `2026/12/30` or `1/2`, i.e., has at least one alphabetic char and does not end with `/`) OR is a single filename with a recognized extension (`.md`, `.mdx`, `.txt`, `.ts`, `.tsx`, `.js`, `.jsx`, `.mjs`, `.cjs`, `.rs`, `.py`, `.go`, `.json`, `.toml`, `.yaml`, `.yml`, `.css`, `.scss`, `.html`, `.svg`, `.sh`, `.sql`, `.pdf`, `.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`) or well-known extensionless root file (`Cargo.lock`, `Makefile`, `Dockerfile`, `justfile`, `README`, `LICENSE`).
  - Applies the same `workspaceRoot` / `baseDir` lexical normalization as `parseMarkdownFileHref`.
- **`derivePreferredWorktreeFromItems(items: ReadonlyArray<Item | ...>, workspaceRoot: string | null): string | null`**
  - Scans the thread's items in reverse order for the most recent `toolCall` whose name is `write` or `edit` (or `bash` with cwd) containing a path under `.worktrees/<wt>/...` (1-level or 2-level driver worktree). Returns `.worktrees/<wt>` or `null`.
- **`markdownUrlTransform(url: string): string`**
  - Replaces `react-markdown`'s `defaultUrlTransform` so `file:` URLs and `<filename>:<line>(:<col>)` are preserved instead of stripped to `""`, while still blocking dangerous protocols (`javascript:`, `data:`, `vbscript:`, etc.) by returning `""`.

### 3.3 Frontend Batched Existence Store (`desktop/src/lib/workspaceFileStat.ts`)

Per-connection / per-thread external store compatible with `useSyncExternalStore`:
- Keyed by `(threadId, preferredWorktree ?? "", relPath)`.
- Value: `{ kind: "file" | "dir" | "missing"; resolvedPath?: string; checkedAt: number }`.
- **TTL:** 30,000 ms.
- **Batching:** `ensureChecked(threadId, relPath, preferredWorktree)` enqueues uncached or expired entries into a per-`(threadId, preferredWorktree)` pending set and schedules a 150 ms debounce timer. On flush, splits into chunks of max 64 paths, deduplicates against in-flight paths, calls `thread/fs/statBatch`, writes results, and notifies only listeners subscribed to those specific `(threadId, relPath)` keys.
- **Invalidation:** `invalidateMissing(threadId)` clears all `"missing"` entries for that thread (invoked when a turn finishes or when a file is newly created), causing subscribed nodes to re-check on next render.
- **Graceful fallback:** If `thread/fs/statBatch` rejects with JSON-RPC method-not-found (`-32601`), marks the store as unsupported for the current connection and silently skips further RPCs; transient errors drop from in-flight without surfacing UI errors.

### 3.4 Context Wiring, `MarkdownText`, & Right-Sidebar Opening

- **New Context:** `desktop/src/contexts/WorkspaceFileOpenerContext.tsx`
  ```ts
  export interface OpenWorkspaceFileOptions {
    line?: number;
  }
  export interface WorkspaceFileOpener {
    threadId: string;
    workspaceRoot: string | null;
    preferredWorktree: string | null;
    statStore: WorkspaceFileStatStore;
    openFile: (relPath: string, options?: OpenWorkspaceFileOptions) => void;
  }
  ```
- **Desktop vs Mobile:** In `MainLayout`, provide `WorkspaceFileOpenerProvider` ONLY when `sess.currentId && !isMobile`. When `isMobile` or outside a thread (e.g., `SettingsSkillsTab`), `useOptionalWorkspaceFileOpener()` returns `null`, and `MarkdownText` renders identically to today.
- **`openFile(relPath, options)` behavior:**
  1. Calls `sess.setPanelOpen(true)` if `!sess.panelOpen`.
  2. Calls `workspaceTabs.openFileTab(relPath, { preview: false, line: options?.line, refreshIfOpen: true })`.
- **`MarkdownText` props & rendering:**
  - Adds optional `baseDir?: string` prop (included in `memo` comparator).
  - Custom `urlTransform={markdownUrlTransform}`.
  - `a` component (`MarkdownLink`):
    - `http(s):` → existing external browser opener.
    - Otherwise, parse via `parseMarkdownFileHref(href, { workspaceRoot, baseDir })`. If parsed and `statStore` reports `kind === "file"`, render a styled clickable link (`role="link"`, `title={resolvedPath}`, theme accent color + underline on hover) calling `openFile(resolvedPath, { line })`. Otherwise render inert `<span>{children}</span>`.
  - `code` component (`MarkdownCode`):
    - Skip fenced code blocks (detect via `className` containing `language-` or AST parent being `pre` — explicitly track inside `pre` via a lightweight context or AST check so `pre > code` is never linkified).
    - For inline `code` whose children is a plain string: parse via `parseInlineCodeFileRef`. If parsed and `statStore` reports `kind === "file"`, render clickable `<code role="link" tabIndex={0} ...>` preserving monospace font + subtle background, adding accent link color, `cursor-pointer`, hover underline, and `title={resolvedPath}`. Click / Enter / Space invokes `openFile(resolvedPath, { line })`. Otherwise render normal `<code>`.
- **Relative links inside opened Markdown files:**
  - `MarkdownFileView` receives `path: string` from `FileTabView`, computes `baseDir` (directory portion of `path`, e.g., `"docs/superpowers/specs"`), and passes `baseDir` to `<MarkdownText text={draft} baseDir={baseDir} />`.

### 3.5 Tab Live-Refresh & Code Line Jump

- **`useWorkspaceTabs.ts`:**
  - Extend `FileTab` with optional `reloadNonce?: number` and `jumpLine?: { line: number; nonce: number }`.
  - Extend `OpenFileTabOptions` with `line?: number` and `refreshIfOpen?: boolean`.
  - When `openFileTab` focuses an already-open `FileTab`:
    - If `refreshIfOpen` is true, increment `reloadNonce`.
    - If `line` is provided, set `jumpLine: { line, nonce: nextNonce() }`.
  - Add `refreshActiveFileTab()` helper called when a turn completes in `App`/`MainLayout` (bumps `reloadNonce` on the active file tab if any).
- **`FileTabView.tsx`:**
  - Accept optional `reloadNonce?: number` and `jumpLine?: { line: number; nonce: number }`.
  - When `reloadNonce` increments while `textLoad.status === "ready"`:
    - If `!dirty`: perform a silent background `readThreadTextFile` without clearing `content`/`draft` or flashing loading state; if `result.modifiedMs !== modifiedMs || result.content !== content`, update `content`, `draft`, `modifiedMs`, and `fileSize` in place.
    - If `dirty`: do not overwrite user's draft; if background check shows `result.modifiedMs !== modifiedMs`, set `conflict = true` so the existing conflict banner offers "Reload latest" / "Overwrite anyway".
- **`CodeFileView.tsx`:**
  - Accept optional `jumpLine?: { line: number; nonce: number }`.
  - Add `data-line-num={index + 1}` on each line row.
  - When `jumpLine` changes and `!editing`, find the matching line element (clamped to `[1, lines.length]`), call `scrollIntoView({ block: "center" })`, and apply a temporary highlight class (`data-highlighted-line="true"`) that clears after 2 seconds.

### 3.6 Right-Sidebar File Tree: Show Dot-Prefixed Folders by Default

- **`desktop/src/components/files/FileExplorerPane.tsx`:**
  - Extract a tiny storage helper (`loadShowHiddenFiles()` / `saveShowHiddenFiles(v)` using `localStorage` key `"yi-agent.files.showHidden"`, defaulting to `true` when absent or unavailable).
  - Initialize `includeHidden` from `loadShowHiddenFiles()` (`true` by default) and persist on toggle click.
  - For rows whose `entry.name.startsWith(".")`, add subtle visual dimming (`opacity-75` when not active/drop-target) so `.worktrees/`, `.yi-agent/`, `.github/`, `.env` are clearly visible without overpowering normal source directories.

### 3.7 Prompt / Skill Guidance

- Update `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` (concise one-line instruction in the formatting/output guidance): when delivering or referencing workspace documents (Specs, Plans, reports, or files), prefer relative Markdown links such as `[Spec](docs/superpowers/specs/...)` so desktop users can open them directly in the sidebar.

## 4. Error Handling & Edge Cases

| Scenario | Behavior |
|---|---|
| Model outputs hypothetical path `` `path/to/foo.md` `` | `statBatch` returns `missing`; stays plain `<code>`, not clickable. |
| Model mentions a directory `` `desktop/src/components` `` | `statBatch` returns `dir`; stays plain `<code>`, not clickable. |
| File created mid-conversation after earlier mention | Turn completion calls `invalidateMissing(threadId)`; re-check promotes link to clickable. |
| File deleted after stat cache hit, before user clicks | `FileTabView` displays error state with Retry button and `statStore.markMissing(threadId, path)` demotes the link. |
| Path points to `.worktrees/feat-x/docs/spec.md`, worktree later merged & deleted | `statBatch` strips `.worktrees/feat-x/`, finds `docs/spec.md` in main, returns `resolvedPath: "docs/spec.md"`. |
| Model writes `docs/spec.md` inside `.worktrees/feat-x` (not yet merged) | `statBatch` falls back to `.worktrees/feat-x/docs/spec.md`, returns `resolvedPath: ".worktrees/feat-x/docs/spec.md"`. |
| Older remote app-server lacks `thread/fs/statBatch` | `-32601` marks store unsupported for connection; silently degrades without error toast. |
| `isMobile === true` or `SettingsSkillsTab` | `WorkspaceFileOpenerContext` is `null`; no RPCs fired, no dead links rendered. |

## 5. Testing & Verification Plan

1. **Rust (`yi-agent-app-server`)**: Unit & RPC tests in `rpc/thread/fs.rs` covering `statBatch` file/dir/missing, path-traversal/symlink escape rejection, 64-item limit, `preferredWorktree` priority, `.worktrees/` 1-level and 2-level fallback, latest `mtime` tie-breaking, and post-removal fallback to main.
2. **TypeScript (`desktop`)**:
   - `workspaceFileLink.test.ts`: Markdown hrefs, inline code heuristics, `file://`, `workspaceRoot`, `baseDir`, `:line:col`, `#anchor`, dangerous scheme rejection, `markdownUrlTransform`.
   - `workspaceFileStat.test.ts`: 150ms debounce batching, 64-chunk splitting, in-flight dedup, 30s TTL, `invalidateMissing`, `-32601` silent fallback.
   - `MarkdownText.test.tsx`: Verified file link & inline code rendering, `resolvedPath` opening, `dir`/`missing` fallback, `pre > code` exclusion, `file://` and `CLAUDE.md:42` links, no-context degradation.
   - `useWorkspaceTabs.test.ts`, `FileTabView.test.tsx`, `CodeFileView.test.tsx`: `refreshIfOpen` silent reload (clean vs dirty conflict), `:line` scroll and highlight.
   - `FileExplorerPane.test.tsx`: Default `includeHidden = true`, `localStorage` persistence, dot-prefixed entry styling.
3. **CI Gates**: `cargo fmt --all`, `just ci-fast` during development, `just ci` before and after merge, and `cd desktop && npm test` + `npm run typecheck`.
