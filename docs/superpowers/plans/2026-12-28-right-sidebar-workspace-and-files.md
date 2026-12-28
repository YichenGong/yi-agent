# Right Sidebar Browser-Style Workspace & Project File Explorer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Overhaul the desktop right sidebar (`ThreadDetailPanel`) into a browser-style multi-tab workspace with a clean New Tab card launcher and add a thread-scoped project file explorer, previewer (Markdown / code / image / PDF), and lightweight text editor backed by `yi-agent-app-server` JSON-RPC (`thread/fs/*`).

**Architecture:** The Rust `yi-agent-app-server` exposes four sandboxed, thread-cwd-confined RPC methods (`thread/fs/list`, `thread/fs/readText`, `thread/fs/writeText`, `thread/fs/readBinary`) with ts-rs generated TypeScript bindings. On the frontend, a pure per-thread tab state hook (`useWorkspaceTabs`) drives a refactored browser-style `ThreadDetailPanel` with a `WorkspaceNewTab` launcher and modular file viewers under `desktop/src/components/files/` (reusing `MarkdownText`, `highlight.js`, and adding `pdfjs-dist` with a locally bundled worker).

**Tech Stack:** Rust (`yi-agent-app-server`, `ts-rs`, `base64`, `image`), React 19, TypeScript, Tailwind CSS v4, Vitest, `react-markdown` (`MarkdownText`), `highlight.js`, `pdfjs-dist`.

## Global Constraints

- **Design spec**: `docs/superpowers/specs/2026-12-28-right-sidebar-workspace-and-files-design.md`.
- **No Tauri fs plugin / no CSP loosening**: All file operations go through `yi-agent-app-server` JSON-RPC (`thread/fs/*`); do NOT add `tauri-plugin-fs` or relax `object-src 'none'` / `frame-src`.
- **Path sandboxing**: Every `thread/fs/*` RPC resolves the project root exclusively from `threadId` via `thread_cwd(...)`. Reject absolute paths, Windows drive/UNC prefixes, NUL bytes, `..` components, symlinks escaping `canonical_root`, and non-regular files (FIFO/socket/device).
- **Size limits**: `thread/fs/readText` & `thread/fs/writeText` max **2 MiB** (`2 * 1024 * 1024` bytes); `thread/fs/readBinary` max total **32 MiB** (`32 * 1024 * 1024` bytes) with max chunk **256 KiB** (`256 * 1024` bytes).
- **Bindings parity**: All new RPC response structs derive `ts_rs::TS` with `#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]` and `#[ts(type = "number")]` on integer timestamps/sizes; `just bindings-check` must pass.
- **UI conventions**: No third-party icon library — use inline `<svg>` matching existing components. All new user-facing copy must be added to both `desktop/src/lib/i18n/messages/en/shell.ts` and `desktop/src/lib/i18n/messages/zh/shell.ts`.
- **Thread dispatch coverage**: Adding `thread/fs/*` methods requires updating `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt` and `owns_coverage` in `rpc/thread/mod.rs`.
- **No commits on `main`**: Work in a dedicated branch/worktree; run `cargo fmt --all` and `just ci-fast` (in `yi-agent-rs/`), `npm test` and `npm run build` (in `desktop/`), and `just ci` before merge.

---

## File Structure

### Backend (`yi-agent-rs/crates/yi-agent-app-server/`)
- **Create**: `src/rpc/thread/fs.rs` — `thread/fs/{list,readText,writeText,readBinary}` handlers, path sandboxing helper (`resolve_confined_path`), binary/MIME detection, atomic write with optimistic mtime lock, and unit tests.
- **Modify**: `src/rpc/thread/mod.rs` — register `pub(crate) mod fs;`, dispatch `fs::owns(method)`, update `owns_coverage` test.
- **Modify**: `src/rpc/thread_methods_baseline.txt` — append the 4 `thread/fs/*` method names.
- **Modify**: `src/protocol_responses.rs` — add `ThreadFsEntry`, `ThreadFsListResult`, `ThreadFsReadTextResult`, `ThreadFsWriteTextResult`, `ThreadFsReadBinaryResult` with `#[derive(TS)]`.
- **Modify**: `src/protocol.rs` — re-export the 5 new response structs.

### Frontend (`desktop/`)
- **Modify**: `desktop/package.json` & `desktop/package-lock.json` — add `pdfjs-dist`.
- **Modify**: `desktop/src/lib/protocol.ts` — re-export generated `ThreadFs*` types.
- **Modify**: `desktop/src/lib/panelWidth.ts` — raise `MAX_PANEL_WIDTH` from `720` to `960`.
- **Create**: `desktop/src/lib/threadFs.ts` — typed RPC wrappers (`listThreadDir`, `readThreadTextFile`, `writeThreadTextFile`, `readThreadBinaryFile`), structured error parser (`file_too_large` / `binary_file` / `conflict` / `unsupported_binary`), extension classifier, and unit tests.
- **Create**: `desktop/src/hooks/useWorkspaceTabs.ts` — per-thread tab store (`Map<threadId, ThreadWorkspaceState>`), singleton dedup, multi-file tabs, close neighbor / fallback to `new_tab`, dirty tracking, and unit tests.
- **Create**: `desktop/src/components/WorkspaceNewTab.tsx` — clean New Tab card grid launcher and component tests.
- **Create**: `desktop/src/components/files/FileIcons.tsx` — inline SVG icons for folders, markdown, code, image, pdf, generic file, and tab types.
- **Create**: `desktop/src/components/files/FileExplorerPane.tsx` — lazy project directory tree with filter, hidden-files toggle, refresh, and tests.
- **Create**: `desktop/src/components/files/MarkdownFileView.tsx` — default `MarkdownText` preview + `Preview | Source` toggle with editable buffer and tests.
- **Create**: `desktop/src/components/files/CodeFileView.tsx` — `highlight.js` read-only view with line numbers + lightweight `<textarea>` editor (`Tab` indent, `Cmd+S`, revert) and tests.
- **Create**: `desktop/src/components/files/ImageFileView.tsx` — checkerboard backdrop, zoom controls (`Fit`, `100%`, `-`, `+`), natural dimensions, SVG `Preview | Source` toggle, and tests.
- **Create**: `desktop/src/components/files/PdfFileView.tsx` — `pdfjs-dist` local-worker `<canvas>` renderer with lazy vertical scroll, page navigation, zoom controls, and tests.
- **Create**: `desktop/src/components/files/FileTabView.tsx` — unified file tab shell (toolbar, dirty propagation, conflict banner, type router, fallback card with Reveal in File Manager) and tests.
- **Modify**: `desktop/src/components/ThreadDetailPanel.tsx` — refactor into browser-style tab strip (`+` button, scrollable tabs, dirty dot, close button, panel collapse) + active tab renderer with `preview` keep-alive.
- **Modify**: `desktop/src/App.tsx` & `desktop/src/components/MainLayout.tsx` — wire `useWorkspaceTabs`, preserve programmatic triggers (`openSubagentTask`, `openInferenceTab`, `ui/gitDiff/focus`), pass `threadId` & `rpc` to `ThreadDetailPanel`.
- **Modify**: `desktop/src/lib/i18n/messages/en/shell.ts` & `desktop/src/lib/i18n/messages/zh/shell.ts` — add localized copy for launcher, tabs, file explorer, viewers, editor, and conflict banners.

---

### Task 1: Backend `thread/fs/*` Response Types & Path-Confined RPC Handlers

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
- Modify: `desktop/src/lib/protocol.ts` (and generated files in `desktop/src/lib/generated/`)

**Interfaces:**
- Produces RPC methods:
  - `thread/fs/list`: params `{ threadId: string, path?: string, includeHidden?: boolean }` -> `ThreadFsListResult`
  - `thread/fs/readText`: params `{ threadId: string, path: string }` -> `ThreadFsReadTextResult` (structured error data `{ code: "file_too_large" | "binary_file", size, maxBytes? }`)
  - `thread/fs/writeText`: params `{ threadId: string, path: string, content: string, expectedModifiedMs?: number }` -> `ThreadFsWriteTextResult` (structured error data `{ code: "conflict", currentModifiedMs }`)
  - `thread/fs/readBinary`: params `{ threadId: string, path: string, offset?: number, maxBytes?: number }` -> `ThreadFsReadBinaryResult` (structured error data `{ code: "file_too_large" | "unsupported_binary", size, maxBytes? }`)
- Produces TS types in `desktop/src/lib/protocol.ts`: `ThreadFsEntry`, `ThreadFsListResult`, `ThreadFsReadTextResult`, `ThreadFsWriteTextResult`, `ThreadFsReadBinaryResult`.

- [ ] **Step 1: Add ts-rs response structs in `protocol_responses.rs` and re-export in `protocol.rs`**

Append to `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`:

```rust
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    #[ts(type = "number | null")]
    pub size: Option<u64>,
    #[ts(type = "number | null")]
    pub modified_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsListResult {
    pub root: String,
    pub path: String,
    pub entries: Vec<ThreadFsEntry>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsReadTextResult {
    pub path: String,
    pub content: String,
    #[ts(type = "number")]
    pub size: u64,
    #[ts(type = "number")]
    pub modified_ms: i64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsWriteTextResult {
    pub path: String,
    #[ts(type = "number")]
    pub size: u64,
    #[ts(type = "number")]
    pub modified_ms: i64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsReadBinaryResult {
    pub path: String,
    pub mime: String,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub offset: u64,
    pub data_base64: String,
    pub eof: bool,
}
```

Re-export those 5 types from `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` alongside the other `protocol_responses::*` re-exports.

- [ ] **Step 2: Write unit tests first in `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`**

Create `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs` with the test module covering:
1. `list_dir_sorts_dirs_first_and_filters_hidden_and_escaping_symlinks`
2. `read_text_reads_utf8_and_rejects_binary_and_oversized_and_traversal`
3. `write_text_atomic_and_detects_expected_modified_ms_conflict`
4. `read_binary_chunks_png_and_pdf_and_svg_and_rejects_unknown_binary`

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn list_dir_sorts_dirs_first_and_filters_hidden() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("zeta")).unwrap();
        std::fs::create_dir(dir.path().join("Alpha")).unwrap();
        std::fs::create_dir(dir.path().join(".hidden_dir")).unwrap();
        std::fs::write(dir.path().join("b.txt"), "hello").unwrap();
        std::fs::write(dir.path().join("A.md"), "# hi").unwrap();
        std::fs::write(dir.path().join(".env"), "SECRET=1").unwrap();

        let res = list_dir_inner(dir.path(), "", false).unwrap();
        let names: Vec<&str> = res.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "zeta", "A.md", "b.txt"]);

        let with_hidden = list_dir_inner(dir.path(), "", true).unwrap();
        assert!(with_hidden.entries.iter().any(|e| e.name == ".env"));
        assert!(with_hidden.entries.iter().any(|e| e.name == ".hidden_dir"));
    }

    #[test]
    fn read_text_rejects_traversal_binary_and_oversized() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("ok.md"), "hello world").unwrap();
        std::fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02\x03").unwrap();
        std::fs::write(dir.path().join("big.txt"), vec![b'a'; (MAX_TEXT_BYTES + 1) as usize])
            .unwrap();

        let ok = read_text_inner(dir.path(), "ok.md").unwrap();
        assert_eq!(ok.content, "hello world");

        assert!(read_text_inner(dir.path(), "../etc/passwd").is_err());
        assert!(read_text_inner(dir.path(), "/etc/passwd").is_err());

        let bin_err = read_text_inner(dir.path(), "bin.dat").unwrap_err();
        assert_eq!(bin_err.code_str(), Some("binary_file"));

        let big_err = read_text_inner(dir.path(), "big.txt").unwrap_err();
        assert_eq!(big_err.code_str(), Some("file_too_large"));
    }

    #[test]
    fn write_text_supports_optimistic_lock_conflict() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("note.md"), "v1").unwrap();
        let initial = read_text_inner(dir.path(), "note.md").unwrap();

        let updated = write_text_inner(dir.path(), "note.md", "v2", Some(initial.modified_ms)).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("note.md")).unwrap(), "v2");

        // Stale expectedModifiedMs must conflict without mutating disk.
        let conflict = write_text_inner(dir.path(), "note.md", "v3", Some(initial.modified_ms - 1000))
            .unwrap_err();
        assert_eq!(conflict.code_str(), Some("conflict"));
        assert_eq!(std::fs::read_to_string(dir.path().join("note.md")).unwrap(), "v2");
        assert!(updated.modified_ms > 0);
    }

    #[test]
    fn read_binary_supports_png_pdf_svg_and_chunks() {
        let dir = TempDir::new().unwrap();
        let mut pdf = b"%PDF-1.7\n".to_vec();
        pdf.extend(vec![b'x'; 512]);
        std::fs::write(dir.path().join("doc.pdf"), &pdf).unwrap();
        std::fs::write(dir.path().join("icon.svg"), "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>").unwrap();
        std::fs::write(dir.path().join("raw.bin"), b"\xde\xad\xbe\xef\x00\x01").unwrap();

        let chunk1 = read_binary_inner(dir.path(), "doc.pdf", 0, 200).unwrap();
        assert_eq!(chunk1.mime, "application/pdf");
        assert!(!chunk1.eof);
        let chunk2 = read_binary_inner(dir.path(), "doc.pdf", 200, 1024).unwrap();
        assert!(chunk2.eof);

        let mut reassembled = base64::engine::general_purpose::STANDARD
            .decode(&chunk1.data_base64)
            .unwrap();
        reassembled.extend(
            base64::engine::general_purpose::STANDARD
                .decode(&chunk2.data_base64)
                .unwrap(),
        );
        assert_eq!(reassembled, pdf);

        let svg = read_binary_inner(dir.path(), "icon.svg", 0, 1024).unwrap();
        assert_eq!(svg.mime, "image/svg+xml");
        assert!(svg.eof);

        let raw_err = read_binary_inner(dir.path(), "raw.bin", 0, 1024).unwrap_err();
        assert_eq!(raw_err.code_str(), Some("unsupported_binary"));
    }
}
```

- [ ] **Step 3: Implement `fs.rs` pure helpers + `owns()` + `handle()` and wire into `rpc/thread/mod.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`, implement:
- Constants:
  - `pub(crate) const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;`
  - `pub(crate) const MAX_BINARY_BYTES: u64 = 32 * 1024 * 1024;`
  - `pub(crate) const MAX_BINARY_CHUNK_BYTES: u64 = 256 * 1024;`
- `pub(crate) fn owns(method: &str) -> bool` matching `"thread/fs/list" | "thread/fs/readText" | "thread/fs/writeText" | "thread/fs/readBinary"`.
- `resolve_confined_path(root: &Path, rel: &str, allow_root: bool) -> Result<(PathBuf, PathBuf, String), FsRpcError>`:
  - Reject NUL bytes, leading `/` or `\`, Windows prefix (`Path::new(rel).components()` containing `Prefix`, `RootDir`, or `ParentDir`).
  - Canonicalize `root` and `root.join(normalized_rel)`.
  - Verify `canonical_target.starts_with(&canonical_root)`.
  - Return `(canonical_root, canonical_target, normalized_rel_with_slashes)`.
- `list_dir_inner`, `read_text_inner`, `write_text_inner`, `read_binary_inner`:
  - `list_dir_inner`: checks `is_dir()`, skips hidden when `!include_hidden`, canonicalizes each entry to exclude symlinks escaping `canonical_root`, sorts dirs first then `name.to_lowercase()`.
  - `read_text_inner`: checks `metadata.is_file()`, rejects `len > MAX_TEXT_BYTES` with `file_too_large`, reads bytes, checks `!bytes.contains(&0)` and `String::from_utf8(bytes)` (else `binary_file`).
  - `write_text_inner`: checks `content.len() as u64 <= MAX_TEXT_BYTES`, checks target is an existing regular file inside `canonical_root`, compares `expected_modified_ms` against current file mtime (ms) returning `conflict` with `currentModifiedMs` on mismatch, writes to a unique sibling temp file in the same parent dir and atomically renames over target (using `std::fs::rename`), returns updated `size` and `modified_ms`.
  - `read_binary_inner`: checks `metadata.is_file()`, rejects `len > MAX_BINARY_BYTES` with `file_too_large`, detects MIME from header magic bytes (PNG/JPEG/GIF/WebP via `image::guess_format`, PDF via `starts_with(b"%PDF-")`, SVG via `.svg` extension + valid UTF-8 containing `<svg`), rejects others with `unsupported_binary`, seeks to `offset` and reads at most `max_bytes.clamp(1, MAX_BINARY_CHUNK_BYTES)` bytes, base64-encodes and returns `eof = offset + read_len >= total_bytes`.
- `pub(crate) async fn handle(state: &mut AppState<'_>, req: &RequestEnvelope, id: RequestId) -> anyhow::Result<Flow>`:
  - Resolves `root` via `crate::server::thread_cwd(state.threads, state.workspaces, state.cfg, thread_id)`.
  - Dispatches the 4 methods using `tokio::task::spawn_blocking` for filesystem I/O and maps `FsRpcError` to `RpcError::invalid_params(...)` (attaching structured `data` JSON `{ code, ... }` for `file_too_large` / `binary_file` / `conflict` / `unsupported_binary`).
- Update `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/mod.rs`:
  - Add `pub(crate) mod fs;`
  - Add `if fs::owns(method) { return fs::handle(state, req, id).await; }`
  - Update `owns_coverage` to include `fs::owns(m)` and update the expected line count from `29` to `33`.
- Append the 4 methods to `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`:
  ```
  thread/fs/list
  thread/fs/readText
  thread/fs/writeText
  thread/fs/readBinary
  ```

- [ ] **Step 4: Run Rust tests & export TypeScript bindings**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::thread::fs) | test(owns_coverage)'
cd yi-agent-rs && just bindings && just bindings-check
```
Expected: All `rpc::thread::fs` and `owns_coverage` tests PASS; `desktop/src/lib/generated/ThreadFs*.ts` generated and `just bindings-check` passes.

- [ ] **Step 5: Re-export generated types in `desktop/src/lib/protocol.ts` and commit**

Add to `desktop/src/lib/protocol.ts`:
```ts
export type { ThreadFsEntry } from "./generated/ThreadFsEntry";
export type { ThreadFsListResult } from "./generated/ThreadFsListResult";
export type { ThreadFsReadTextResult } from "./generated/ThreadFsReadTextResult";
export type { ThreadFsWriteTextResult } from "./generated/ThreadFsWriteTextResult";
export type { ThreadFsReadBinaryResult } from "./generated/ThreadFsReadBinaryResult";
```

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated desktop/src/lib/protocol.ts
git commit -m "feat(app-server): add sandboxed thread/fs RPCs and TS bindings"
```

---

### Task 2: Frontend `threadFs` RPC Client & File Classification Layer

**Files:**
- Create: `desktop/src/lib/threadFs.ts`
- Test: `desktop/src/lib/threadFs.test.ts`

**Interfaces:**
- Consumes: `RpcClient` (`desktop/src/lib/rpc.ts`), `ThreadFs*` types (`desktop/src/lib/protocol.ts`).
- Produces:
  - `type FileViewerKind = "markdown" | "image" | "pdf" | "code"`
  - `function classifyFileKind(path: string): FileViewerKind`
  - `function isSvgPath(path: string): boolean`
  - `function highlightLanguageForPath(path: string): string | null`
  - `type ThreadFsErrorCode = "file_too_large" | "binary_file" | "conflict" | "unsupported_binary" | "unknown"`
  - `class ThreadFsError extends Error { code: ThreadFsErrorCode; size?: number; maxBytes?: number; currentModifiedMs?: number }`
  - `listThreadDir(call, threadId, path?, includeHidden?): Promise<ThreadFsListResult>`
  - `readThreadTextFile(call, threadId, path): Promise<ThreadFsReadTextResult>`
  - `writeThreadTextFile(call, threadId, path, content, expectedModifiedMs?): Promise<ThreadFsWriteTextResult>`
  - `readThreadBinaryFile(call, threadId, path, signal?): Promise<{ bytes: Uint8Array; mime: string; totalBytes: number }>`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/threadFs.test.ts`**

```ts
import { describe, expect, it, vi } from "vitest";
import {
  classifyFileKind,
  highlightLanguageForPath,
  isSvgPath,
  readThreadBinaryFile,
  ThreadFsError,
  writeThreadTextFile,
} from "./threadFs";

describe("classifyFileKind", () => {
  it("maps markdown, image, pdf, and code extensions", () => {
    expect(classifyFileKind("README.md")).toBe("markdown");
    expect(classifyFileKind("docs/guide.MDX")).toBe("markdown");
    expect(classifyFileKind("assets/logo.png")).toBe("image");
    expect(classifyFileKind("icons/mark.svg")).toBe("image");
    expect(isSvgPath("icons/mark.SVG")).toBe(true);
    expect(classifyFileKind("reports/q4.pdf")).toBe("pdf");
    expect(classifyFileKind("src/main.rs")).toBe("code");
    expect(highlightLanguageForPath("src/main.rs")).toBe("rust");
    expect(highlightLanguageForPath("src/app.tsx")).toBe("typescript");
  });
});

describe("readThreadBinaryFile", () => {
  it("reassembles multi-chunk base64 responses into exact bytes", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce({
        path: "doc.pdf",
        mime: "application/pdf",
        totalBytes: 6,
        offset: 0,
        dataBase64: btoa("abc"),
        eof: false,
      })
      .mockResolvedValueOnce({
        path: "doc.pdf",
        mime: "application/pdf",
        totalBytes: 6,
        offset: 3,
        dataBase64: btoa("def"),
        eof: true,
      });

    const result = await readThreadBinaryFile(call, "t1", "doc.pdf");
    expect(result.mime).toBe("application/pdf");
    expect(new TextDecoder().decode(result.bytes)).toBe("abcdef");
    expect(call).toHaveBeenCalledTimes(2);
  });
});

describe("ThreadFsError parsing", () => {
  it("extracts conflict currentModifiedMs from RPC error data", async () => {
    const call = vi.fn().mockRejectedValue({
      message: "file modified externally",
      data: { code: "conflict", currentModifiedMs: 1700000000 },
    });

    await expect(writeThreadTextFile(call, "t1", "a.md", "hi", 1600000000)).rejects.toMatchObject({
      code: "conflict",
      currentModifiedMs: 1700000000,
    });
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/threadFs.test.ts`
Expected: FAIL (module `./threadFs` not found).

- [ ] **Step 3: Implement `desktop/src/lib/threadFs.ts`**

Implement the 4 RPC wrappers, base64-to-`Uint8Array` decoder, chunked reassembly loop (respecting `AbortSignal`), structured `ThreadFsError` parser, `classifyFileKind`, `isSvgPath`, `highlightLanguageForPath`, and `formatFileSize`.

- [ ] **Step 4: Run test to verify it passes and commit**

Run: `cd desktop && npx vitest run src/lib/threadFs.test.ts`
Expected: PASS.

```bash
git add desktop/src/lib/threadFs.ts desktop/src/lib/threadFs.test.ts
git commit -m "feat(desktop): add threadFs RPC client and file classification"
```

---

### Task 3: Per-Thread Browser Tab State Engine (`useWorkspaceTabs`) & Panel Width

**Files:**
- Create: `desktop/src/hooks/useWorkspaceTabs.ts`
- Test: `desktop/src/hooks/useWorkspaceTabs.test.ts`
- Modify: `desktop/src/lib/panelWidth.ts`

**Interfaces:**
- Produces:
  - `export type SingletonTabKind = "files" | "subagents" | "processes" | "diff" | "inference" | "preview";`
  - `export type WorkspaceTab = { id: string; kind: "new_tab" } | { id: string; kind: SingletonTabKind } | { id: string; kind: "file"; path: string; title: string; dirty?: boolean };`
  - `export interface ThreadWorkspaceState { tabs: WorkspaceTab[]; activeTabId: string; }`
  - `export function createInitialWorkspaceState(): ThreadWorkspaceState`
  - Pure reducer/transition functions (`openNewTab`, `openSingletonTab`, `openFileTab`, `activateTab`, `closeTab`, `setFileTabDirty`) + `useWorkspaceTabs(threadId: string | null)` React hook returning `{ tabs, activeTab, openNewTab, openSingletonTab, openFileTab, activateTab, closeTab, setFileTabDirty }`.

- [ ] **Step 1: Write failing unit tests in `desktop/src/hooks/useWorkspaceTabs.test.ts`**

Cover:
1. Initial state has 1 `new_tab` and it is active.
2. `openSingletonTab(state, "files")` replaces active `new_tab` in place.
3. `openSingletonTab(state, "files")` when `"files"` is already open activates the existing `"files"` tab and removes a redundant active `new_tab`.
4. `openFileTab(state, "docs/README.md")` appends a new `file` tab with `title: "README.md"` and activates it; calling again for `"docs/README.md"` focuses the existing tab without duplicating.
5. `closeTab` activates right neighbor, else left neighbor; closing the **last** remaining tab replaces it with a fresh `new_tab`.
6. `setFileTabDirty(state, tabId, true)` marks the file tab dirty without mutating other tabs.
7. `useWorkspaceTabs` keeps separate `ThreadWorkspaceState` per `threadId` in memory across thread switches.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts`
Expected: FAIL.

- [ ] **Step 3: Implement `desktop/src/hooks/useWorkspaceTabs.ts` and widen `MAX_PANEL_WIDTH` in `panelWidth.ts`**

- Implement pure state helpers + `useWorkspaceTabs(threadId)` using a `Map<string, ThreadWorkspaceState>` in React state so switching threads preserves open tabs in memory.
- Update `MAX_PANEL_WIDTH` in `desktop/src/lib/panelWidth.ts` from `720` to `960`.

- [ ] **Step 4: Run tests and commit**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts src/lib/panelWidth.test.ts`
Expected: PASS (if `panelWidth.test.ts` asserts `720`, update that test to `960`).

```bash
git add desktop/src/hooks/useWorkspaceTabs.ts desktop/src/hooks/useWorkspaceTabs.test.ts desktop/src/lib/panelWidth.ts
git commit -m "feat(desktop): add per-thread workspace tab state and widen max panel width"
```

---

### Task 4: Shared File/Tab Icons, i18n Copy & `WorkspaceNewTab` Launcher

**Files:**
- Create: `desktop/src/components/files/FileIcons.tsx`
- Create: `desktop/src/components/WorkspaceNewTab.tsx`
- Test: `desktop/src/components/WorkspaceNewTab.test.tsx`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`

**Interfaces:**
- Consumes: `SingletonTabKind` (`useWorkspaceTabs.ts`), `useI18n` (`../lib/i18n`).
- Produces:
  - `FileIcon({ kind, className })`, `TabIcon({ kind, path, className })` from `FileIcons.tsx`.
  - `WorkspaceNewTab({ onSelect, showDiff, showInference, showPreview, activeSubagentCount, activeProcessCount })`.

- [ ] **Step 1: Add all new i18n keys to both `en/shell.ts` and `zh/shell.ts`**

Add keys under `app.workspace.*` and `app.files.*` in both locale files:
- `app.detail.tab.files`: `"Files"` / `"文件"`
- `app.detail.tab.newTab`: `"New tab"` / `"新标签页"`
- `app.workspace.newTabTitle`: `"Workspace"` / `"工作区"`
- `app.workspace.newTabSubtitle`: `"Choose a view to open in a new tab"` / `"选择要打开的功能视图"`
- `app.workspace.card.files.desc`: `"Browse, preview, and edit project files"` / `"浏览、预览与编辑当前项目文件"`
- `app.workspace.card.subagents.desc`: `"Inspect subagent tasks and traces"` / `"查看并追踪子 agent 任务与执行轨迹"`
- `app.workspace.card.processes.desc`: `"Monitor managed background processes"` / `"监控与管理后台子进程输出"`
- `app.workspace.card.diff.desc`: `"Review git changes in this session"` / `"查看当前会话的代码变更"`
- `app.workspace.card.inference.desc`: `"Live token throughput and telemetry"` / `"查看实时推理速度与遥测数据"`
- `app.workspace.card.preview.desc`: `"Interactive local dev preview stage"` / `"交互式本地实时演播预览台"`
- `app.workspace.tab.add`: `"Open new tab"` / `"新建标签页"`
- `app.workspace.tab.close`: `"Close tab"` / `"关闭标签页"`
- `app.files.filterPlaceholder`: `"Filter files…"` / `"过滤文件名…"`
- `app.files.showHidden`: `"Show hidden files"` / `"显示隐藏文件"`
- `app.files.refresh`: `"Refresh"` / `"刷新"`
- `app.files.emptyDir`: `"This directory is empty"` / `"当前目录为空"`
- `app.files.noWorkspace`: `"No project directory associated with this session"` / `"当前会话未关联项目目录"`
- `app.files.mode.preview`: `"Preview"` / `"预览"`
- `app.files.mode.source`: `"Source"` / `"源码"`
- `app.files.action.edit`: `"Edit"` / `"编辑"`
- `app.files.action.save`: `"Save"` / `"保存"`
- `app.files.action.saving`: `"Saving…"` / `"保存中…"`
- `app.files.action.revert`: `"Revert"` / `"还原"`
- `app.files.action.reload`: `"Reload"` / `"重新加载"`
- `app.files.action.wrap`: `"Wrap"` / `"自动换行"`
- `app.files.action.reveal`: `"Reveal in file manager"` / `"在文件管理器中显示"`
- `app.files.conflict.banner`: `"This file was modified externally since you opened it."` / `"该文件在你打开后已被外部修改。"`
- `app.files.conflict.reload`: `"Reload latest"` / `"加载最新内容"`
- `app.files.conflict.overwrite`: `"Overwrite anyway"` / `"强制覆盖保存"`
- `app.files.unsaved.prompt`: `"You have unsaved changes in {name}."` / `"{name} 有未保存的修改。"`
- `app.files.unsaved.save`: `"Save & close"` / `"保存并关闭"`
- `app.files.unsaved.discard`: `"Discard"` / `"放弃修改"`
- `app.files.unsaved.cancel`: `"Cancel"` / `"取消"`
- `app.files.fallback.binary`: `"Binary file cannot be previewed as text."` / `"二进制文件不支持文本预览或编辑。"`
- `app.files.fallback.tooLarge`: `"File exceeds the inline preview size limit ({size})."` / `"文件超过内嵌预览大小限制（{size}）。"`
- `app.files.zoom.fit`: `"Fit"` / `"适应"`
- `app.files.pdf.pageOf`: `"{page} / {total}"` / `"{page} / {total}"`

- [ ] **Step 2: Write failing test for `WorkspaceNewTab` in `desktop/src/components/WorkspaceNewTab.test.tsx`**

Verify:
- Renders Files, Subagents, Processes cards by default.
- Respects `showDiff`, `showInference`, `showPreview` gating flags.
- Clicking the Files card calls `onSelect("files")`; clicking Subagents calls `onSelect("subagents")`.

- [ ] **Step 3: Implement `FileIcons.tsx` and `WorkspaceNewTab.tsx`**

- Clean, airy layout with subtle borders, responsive `grid-cols-1 @[420px]:grid-cols-2` (or `sm:grid-cols-2` / flex-wrap responsive grid that adapts to panel width), crisp inline SVG icons, optional live count pill for active subagents/processes, and smooth hover/press transitions.

- [ ] **Step 4: Run tests and commit**

Run: `cd desktop && npx vitest run src/components/WorkspaceNewTab.test.tsx src/lib/i18n`
Expected: PASS (i18n parity tests verify `en` and `zh` keys match).

```bash
git add desktop/src/components/files/FileIcons.tsx desktop/src/components/WorkspaceNewTab.tsx desktop/src/components/WorkspaceNewTab.test.tsx desktop/src/lib/i18n/messages/en/shell.ts desktop/src/lib/i18n/messages/zh/shell.ts
git commit -m "feat(desktop): add WorkspaceNewTab launcher, icons, and i18n keys"
```

---

### Task 5: Project Directory Tree (`FileExplorerPane`)

**Files:**
- Create: `desktop/src/components/files/FileExplorerPane.tsx`
- Test: `desktop/src/components/files/FileExplorerPane.test.tsx`

**Interfaces:**
- Consumes: `listThreadDir`, `formatFileSize` (`../../lib/threadFs`), `FileIcon` (`./FileIcons`).
- Produces: `FileExplorerPane({ threadId, call, onOpenFile })`.

- [ ] **Step 1: Write failing tests in `desktop/src/components/files/FileExplorerPane.test.tsx`**

Verify:
1. Initial render calls `thread/fs/list` with `path: ""` and `includeHidden: false`, displaying folders before files.
2. Clicking a folder lazily fetches its children (`path: "src"`) and expands; clicking again collapses without refetching.
3. Clicking a file calls `onOpenFile("README.md")`.
4. Typing in filter input narrows displayed files; toggling hidden files refetches with `includeHidden: true`; clicking Refresh reloads.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `FileExplorerPane.tsx`**

- Maintain `entriesByDir: Record<string, ThreadFsEntry[]>`, `expandedDirs: Set<string>`, `loadingDirs: Set<string>`, `filter: string`, `includeHidden: boolean`, `rootPath: string | null`, `error: string | null`.
- Reset cache whenever `threadId` or `includeHidden` changes.
- Compact toolbar: workspace basename (tooltip = full `rootPath`), filter input, hidden toggle button, refresh button.
- Indented tree rows (`paddingLeft: depth * 14 + 8`), chevron for dirs, `FileIcon` for files, right-aligned subtle file size.

- [ ] **Step 4: Run tests and commit**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: PASS.

```bash
git add desktop/src/components/files/FileExplorerPane.tsx desktop/src/components/files/FileExplorerPane.test.tsx
git commit -m "feat(desktop): add lazy-loading FileExplorerPane directory tree"
```

---

### Task 6: Markdown & Code/Text Viewers and Lightweight Editor

**Files:**
- Create: `desktop/src/components/files/MarkdownFileView.tsx`
- Create: `desktop/src/components/files/CodeFileView.tsx`
- Test: `desktop/src/components/files/MarkdownFileView.test.tsx`
- Test: `desktop/src/components/files/CodeFileView.test.tsx`

**Interfaces:**
- Consumes: `MarkdownText` (`../MarkdownText`), `highlight.js`, `highlightLanguageForPath` (`../../lib/threadFs`).
- Produces:
  - `MarkdownFileView({ content, draft, onDraftChange, mode, onSave, saving })`
  - `CodeFileView({ path, content, draft, onDraftChange, editing, onEnterEdit, wordWrap, onSave, saving })`

- [ ] **Step 1: Write failing tests for both components**

- `MarkdownFileView.test.tsx`:
  - Renders `MarkdownText` in `mode="preview"` using `draft` (so unsaved edits preview live).
  - Renders monospace `<textarea>` in `mode="source"`, updates `onDraftChange`, handles `Tab` indent and `Cmd+S` / `Ctrl+S` calling `onSave`.
- `CodeFileView.test.tsx`:
  - Renders syntax-highlighted lines with line numbers in read-only mode (`editing={false}`).
  - Double-clicking calls `onEnterEdit`.
  - In `editing={true}`, renders `<textarea>` with `Tab` inserting 2 spaces and `Cmd+S` / `Ctrl+S` calling `onSave`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd desktop && npx vitest run src/components/files/MarkdownFileView.test.tsx src/components/files/CodeFileView.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `MarkdownFileView.tsx` and `CodeFileView.tsx`**

- `MarkdownFileView.tsx`:
  - Preview mode: scrollable document container with comfortable padding (`px-5 py-4 max-w-none`) rendering `<MarkdownText text={draft} />`.
  - Source mode: full-height monospace `<textarea>` with `spellCheck={false}`, `Tab` -> insert `"  "`, `(metaKey || ctrlKey) && key === "s"` -> `e.preventDefault(); onSave()`.
- `CodeFileView.tsx`:
  - Read-only mode: memoized `hljs.highlight(draft, { language })` (falling back to escaped plain text if language unknown or file > 200 KiB for snappy rendering), split by `\n` into line-numbered rows, optional `whitespace-pre-wrap` when `wordWrap` is true.
  - Edit mode: same lightweight monospace `<textarea>` behavior as `MarkdownFileView`.

- [ ] **Step 4: Run tests and commit**

Run: `cd desktop && npx vitest run src/components/files/MarkdownFileView.test.tsx src/components/files/CodeFileView.test.tsx`
Expected: PASS.

```bash
git add desktop/src/components/files/MarkdownFileView.tsx desktop/src/components/files/MarkdownFileView.test.tsx desktop/src/components/files/CodeFileView.tsx desktop/src/components/files/CodeFileView.test.tsx
git commit -m "feat(desktop): add MarkdownFileView and CodeFileView with inline editing"
```

---

### Task 7: Image Viewer & PDF Viewer (`pdfjs-dist`)

**Files:**
- Modify: `desktop/package.json` & `desktop/package-lock.json`
- Create: `desktop/src/components/files/ImageFileView.tsx`
- Create: `desktop/src/components/files/PdfFileView.tsx`
- Test: `desktop/src/components/files/ImageFileView.test.tsx`
- Test: `desktop/src/components/files/PdfFileView.test.tsx`

**Interfaces:**
- Consumes: `readThreadBinaryFile` (`../../lib/threadFs`), `pdfjs-dist`.
- Produces:
  - `ImageFileView({ threadId, path, call, zoom, onZoomChange, onNaturalSize })`
  - `PdfFileView({ threadId, path, call, page, onPageChange, onTotalPages, zoom })`

- [ ] **Step 1: Install `pdfjs-dist` in `desktop/`**

Run: `cd desktop && npm install pdfjs-dist`

- [ ] **Step 2: Write failing tests for `ImageFileView` and `PdfFileView`**

- `ImageFileView.test.tsx`: mocks `readThreadBinaryFile` returning PNG bytes, verifies `<img src="blob:...">` renders, zoom scales image, and object URL is revoked on unmount.
- `PdfFileView.test.tsx`: mocks `pdfjs-dist` (`getDocument`) and `readThreadBinaryFile`, verifies page count callback, `<canvas>` rendering for visible pages, and error state on failure.

- [ ] **Step 3: Implement `ImageFileView.tsx` and `PdfFileView.tsx`**

- `ImageFileView.tsx`:
  - Loads via `readThreadBinaryFile(call, threadId, path, abortController.signal)`.
  - Creates `URL.createObjectURL(new Blob([bytes], { type: mime }))` and revokes on cleanup.
  - Renders inside a checkerboard-background scroll canvas; supports `"fit"` (`max-w-full max-h-full object-contain`) and numeric zoom multipliers (`0.25` to `4.0`).
  - Captures `naturalWidth` / `naturalHeight` on `onLoad` and reports via `onNaturalSize`.
- `PdfFileView.tsx`:
  - Configures worker locally with Vite URL import:
    ```ts
    import * as pdfjsLib from "pdfjs-dist";
    import pdfWorkerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
    pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;
    ```
  - Loads PDF bytes via `readThreadBinaryFile`, opens document via `pdfjsLib.getDocument({ data: bytes })`, and destroys the document task on unmount.
  - Renders a vertical list of page containers; uses `IntersectionObserver` (with `rootMargin: "300px"`) to lazily render visible pages onto `<canvas>` scaled by `window.devicePixelRatio`, cancelling in-flight `renderTask` on zoom/unmount.
  - Scrolls to target page when `page` prop changes from toolbar input/prev/next buttons.

- [ ] **Step 4: Run tests and commit**

Run: `cd desktop && npx vitest run src/components/files/ImageFileView.test.tsx src/components/files/PdfFileView.test.tsx`
Expected: PASS.

```bash
git add desktop/package.json desktop/package-lock.json desktop/src/components/files/ImageFileView.tsx desktop/src/components/files/ImageFileView.test.tsx desktop/src/components/files/PdfFileView.tsx desktop/src/components/files/PdfFileView.test.tsx
git commit -m "feat(desktop): add ImageFileView and local-worker PdfFileView"
```

---

### Task 8: Unified File Tab Shell (`FileTabView`)

**Files:**
- Create: `desktop/src/components/files/FileTabView.tsx`
- Test: `desktop/src/components/files/FileTabView.test.tsx`

**Interfaces:**
- Consumes: `threadFs.ts`, `MarkdownFileView`, `CodeFileView`, `ImageFileView`, `PdfFileView`, `@tauri-apps/plugin-opener` (`revealItemInDir`).
- Produces: `FileTabView({ threadId, path, workspaceRoot, call, onDirtyChange, registerSaveHandler })`.

- [ ] **Step 1: Write failing tests in `desktop/src/components/files/FileTabView.test.tsx`**

Verify:
1. Markdown file opens in Preview mode by default; clicking Source toggles to editable source; editing calls `onDirtyChange(true)`; clicking Save calls `thread/fs/writeText` with `expectedModifiedMs` and clears dirty.
2. When `thread/fs/writeText` rejects with `conflict`, inline conflict banner appears with **Reload latest** and **Overwrite anyway** buttons; clicking **Overwrite anyway** retries `writeText` without `expectedModifiedMs`.
3. When `thread/fs/readText` rejects with `binary_file` or `file_too_large`, renders the fallback card instead of crashing.
4. SVG file opens in Image Preview mode and provides a `Preview | Source` toggle.

- [ ] **Step 2: Run test to verify failure**

Run: `cd desktop && npx vitest run src/components/files/FileTabView.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `FileTabView.tsx`**

- Orchestrates file loading, draft buffer, `savedContent`, `modifiedMs`, `dirty` state sync, conflict banner, reload action, and type-specific toolbar controls (`Preview | Source` for Markdown/SVG, `Edit | Save | Revert | Wrap` for Code, zoom controls for Image, page + zoom controls for PDF).
- Exposes an imperative `save()` callback via `registerSaveHandler` so the tab bar's unsaved-close prompt can execute "Save & close".
- Fallback card shows filename, path, formatted size, reason, and "Reveal in file manager" button (when `workspaceRoot` is present and running in Tauri desktop).

- [ ] **Step 4: Run tests and commit**

Run: `cd desktop && npx vitest run src/components/files/FileTabView.test.tsx`
Expected: PASS.

```bash
git add desktop/src/components/files/FileTabView.tsx desktop/src/components/files/FileTabView.test.tsx
git commit -m "feat(desktop): add unified FileTabView shell with conflict handling"
```

---

### Task 9: Browser-Style `ThreadDetailPanel` Integration, `App`/`MainLayout` Wiring & Full Verification

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Test: `desktop/src/components/ThreadDetailPanel.test.tsx` (create or update existing tests)

**Interfaces:**
- Consumes: `useWorkspaceTabs`, `WorkspaceNewTab`, `FileExplorerPane`, `FileTabView`, `TabIcon`.
- Produces: Browser-style multi-tab right sidebar fully wired into `App` and `MainLayout`.

- [ ] **Step 1: Refactor `ThreadDetailPanel.tsx` to browser-style tabs**

- Replace the fixed tab header with:
  - Horizontally scrollable tab strip rendering `tabs: WorkspaceTab[]`. Each tab has `TabIcon`, title (with `title={tab.path}` tooltip for file tabs), unsaved dirty dot (`tab.kind === "file" && tab.dirty`), and close `×` button.
  - `+` button right after the tabs calling `onNewTab()`.
  - Panel collapse `×` button at far right calling `onClose()`.
- Unsaved close guard: when closing a dirty `file` tab, show a compact inline confirmation bar at the top of the panel (**Save & close** / **Discard** / **Cancel**).
- Body dispatcher:
  - `new_tab` -> `<WorkspaceNewTab ... />`
  - `files` -> `<FileExplorerPane ... />`
  - `file` -> `<FileTabView key={tab.id} ... />`
  - `subagents` -> existing `SubagentTrace` / `SubagentRail`
  - `processes` -> existing `ProcessDetail` / `ProcessRail`
  - `diff` -> existing `GitDiffView`
  - `inference` -> existing `InferencePanel`
  - `preview` -> keep-alive CSS-hidden mount whenever a `preview` tab is present in `tabs` (same `key={previewProps.threadId}` invariant as before).
- Update `viewportSafeWidth` clamp so dragged width respects up to `960px` and at most `60%` of viewport width.

- [ ] **Step 2: Wire `useWorkspaceTabs` in `App.tsx` and `MainLayout.tsx`**

- Instantiate `const workspaceTabs = useWorkspaceTabs(sess.currentId);` in `App.tsx`.
- Update `openSubagentTask`, `openInferenceTab`, `changeDetailTab` (for `ui/gitDiff/focus` and tab side effects like `loadThreadDiff` / clearing `proc.openProcessId` / `trace.controller.tabChanged`) to route through `workspaceTabs.openSingletonTab(...)` and react to `workspaceTabs.activeTab`.
- Keep `closeSubagentPanel` closing the sidebar (`setPanelOpen(false)`) without clearing `workspaceTabs` so reopening restores open tabs.
- Pass `threadId`, `workspaceRoot` (from active thread's `cwd`), `call` (RPC request helper), and `workspaceTabs` props through `MainLayout.tsx` into `ThreadDetailPanel`.

- [ ] **Step 3: Write/update component tests for `ThreadDetailPanel`**

Verify:
1. Initial render shows the New Tab launcher with large cards.
2. Clicking Files card replaces launcher with File Explorer; clicking `+` opens another launcher; clicking Subagents opens Subagents tab alongside Files.
3. Opening a file from Explorer appends a file tab; closing the last tab returns to the launcher.
4. Closing a dirty file tab prompts Save/Discard/Cancel before closing.
5. `LivePreviewPanel` stays mounted while its tab is open and inactive, and unmounts when its tab is closed.

- [ ] **Step 4: Run full frontend & backend verification + visual screenshot check**

Run:
```bash
cd desktop && npm test && npx tsc --noEmit && npm run build
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Use the `ui-screenshot` skill to visually verify light and dark themes for:
- Initial New Tab launcher,
- Multi-tab bar with Files + Subagents + open Markdown/Code/Image/PDF tabs,
- Markdown preview & source edit modes,
- Code view & edit modes,
- Image & PDF viewers.

- [ ] **Step 5: Commit and update project progress docs if applicable**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx desktop/src/App.tsx desktop/src/components/MainLayout.tsx
git commit -m "feat(desktop): overhaul right sidebar into browser-style workspace with file tabs"
```

---

## Self-Review Checklist
- Spec §1 (Goals & Non-Goals): Covered across Tasks 1–9.
- Spec §2 (Browser tab strip, New Tab launcher, singleton dedup, per-thread memory, Live Preview keep-alive, 960px max width): Covered in Tasks 3, 4, 9.
- Spec §3 (File Explorer, Markdown preview/source, Code highlight/edit, Image zoom + SVG source, PDF local-worker canvas, fallback card): Covered in Tasks 5, 6, 7, 8.
- Spec §4 (`thread/fs/{list,readText,writeText,readBinary}`, path confinement, 2 MiB / 32 MiB limits, optimistic mtime lock, ts-rs bindings): Covered in Task 1 & Task 2.
- Spec §6 (Rust tests, `bindings-check`, Vitest, `tsc`, `npm run build`, `ui-screenshot`): Covered in Tasks 1–9.
