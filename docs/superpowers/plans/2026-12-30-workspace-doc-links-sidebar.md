# Workspace Document Hyperlinks & Right-Sidebar Viewer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make verified workspace document and file references in Markdown messages clickable hyperlinks that open in the right-sidebar file viewer (with worktree mapping, live reload on re-open, `:line` jump, and dot-prefixed folders visible by default in the file tree).

**Architecture:** Add a sandboxed `thread/fs/statBatch` RPC in `yi-agent-app-server` with bidirectional `.worktrees/` resolution, pair it with a pure frontend path parser (`workspaceFileLink.ts`) and a debounced per-thread existence store (`workspaceFileStat.ts`), inject a desktop-only `WorkspaceFileOpenerContext` from `MainLayout` into `MarkdownText` and `MarkdownFileView`, add silent refresh + `:line` jump to `useWorkspaceTabs`/`FileTabView`/`CodeFileView`, and default `FileExplorerPane` to showing dot-prefixed entries.

**Tech Stack:** Rust (`yi-agent-app-server`, `ts-rs`, `yi-agent-core`), TypeScript, React 19, `react-markdown`, Vitest, Testing Library.

## Global Constraints

- Never modify or commit directly on `main`; work inside a dedicated git worktree and merge via `git merge --no-ff`.
- Preserve `thread/fs/*` sandbox confinement (`resolve_confined_path`): never allow paths or symlinks escaping the thread's `cwd`.
- Never allow dangerous URL protocols (`javascript:`, `data:`, `vbscript:`) to render as active `<a>` links in `MarkdownText`.
- On `isMobile === true` or outside a thread context (e.g., `SettingsSkillsTab`), `WorkspaceFileOpenerContext` must be `null` so no dead links or RPCs are triggered.
- Keep `MarkdownText` `memo` fast during streaming: stat updates must only re-render the subscribed link/code node, never force full message re-parse.
- Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` and `npm test` + `npm run typecheck` in `desktop/` before committing; update `docs/project-management/` on completion.

---

## File Structure

| File | Action | Responsibility |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs` | Modify | Define `ThreadFsStatKind`, `ThreadFsStatEntry`, `ThreadFsStatBatchResult` with `ts-rs` export |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs` | Modify | Implement `thread/fs/statBatch` parsing, worktree discovery, bidirectional mapping, and unit tests |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt` | Modify | Register `thread/fs/statBatch` in the baseline method list |
| `desktop/src/lib/generated/ThreadFsStat*.ts` | Create (generated) | Generated TypeScript bindings from `ts-rs` |
| `desktop/src/lib/threadFs.ts` | Modify | Add `statThreadPaths` RPC wrapper |
| `desktop/src/lib/workspaceFileLink.ts` | Create | Pure path parser, inline-code heuristic, `markdownUrlTransform`, `derivePreferredWorktreeFromItems` |
| `desktop/src/lib/workspaceFileLink.test.ts` | Create | Unit tests for path parsing and heuristics |
| `desktop/src/lib/workspaceFileStat.ts` | Create | Per-thread debounced batched stat store with TTL, 64-chunking, invalidation, `-32601` fallback |
| `desktop/src/lib/workspaceFileStat.test.ts` | Create | Unit tests for batching, caching, invalidation, fallback |
| `desktop/src/contexts/WorkspaceFileOpenerContext.tsx` | Create | Stable React Context providing `openFile`, `statStore`, `workspaceRoot`, `preferredWorktree` |
| `desktop/src/components/MarkdownText.tsx` | Modify | Custom `urlTransform`, clickable verified `a` and inline `code`, `baseDir` prop, `pre > code` guard |
| `desktop/src/components/MarkdownText.test.tsx` | Modify | Tests for workspace file links, inline code links, `file://`, `:line`, `pre > code`, fallback |
| `desktop/src/hooks/useWorkspaceTabs.ts` | Modify | Add `reloadNonce`, `jumpLine`, `refreshIfOpen`, `line`, `refreshActiveFileTab` |
| `desktop/src/hooks/useWorkspaceTabs.test.ts` | Modify | Tests for `refreshIfOpen`, `line`, `refreshActiveFileTab` |
| `desktop/src/components/files/FileTabView.tsx` | Modify | Silent reload on `reloadNonce` (clean vs dirty conflict), pass `path`/`baseDir` and `jumpLine` |
| `desktop/src/components/files/FileTabView.test.tsx` | Modify | Tests for silent reload and dirty conflict handling |
| `desktop/src/components/files/MarkdownFileView.tsx` | Modify | Compute `baseDir` from `path` and pass to `MarkdownText` |
| `desktop/src/components/files/CodeFileView.tsx` | Modify | Scroll and briefly highlight target line when `jumpLine` changes |
| `desktop/src/components/files/CodeFileView.test.tsx` | Modify | Tests for `:line` scroll and highlight |
| `desktop/src/components/ThreadDetailPanel.tsx` | Modify | Forward `tab.reloadNonce`, `tab.jumpLine` into `FileTabView` |
| `desktop/src/components/files/FileExplorerPane.tsx` | Modify | Default `includeHidden` to `true`, persist in `localStorage`, subtly dim dot-prefixed entries |
| `desktop/src/components/files/FileExplorerPane.test.tsx` | Modify | Update and expand tests for default `includeHidden = true` and persistence |
| `desktop/src/components/MainLayout.tsx` | Modify | Instantiate `WorkspaceFileStatStore`, wire `WorkspaceFileOpenerProvider` (desktop only) and turn-end refresh |
| `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` | Modify | Add concise formatting guidance to prefer relative Markdown links for workspace documents |

---

### Task 1: Backend `thread/fs/statBatch` RPC with Bidirectional Worktree Mapping

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
- Generate: `desktop/src/lib/generated/ThreadFsStatKind.ts`, `ThreadFsStatEntry.ts`, `ThreadFsStatBatchResult.ts`

**Interfaces:**
- Consumes: `resolve_confined_path(root: &Path, rel: &str, allow_empty: bool)` in `rpc/thread/fs.rs`.
- Produces: JSON-RPC method `thread/fs/statBatch` accepting `{ threadId: string, paths: string[], preferredWorktree?: string }` and returning `ThreadFsStatBatchResult { entries: Vec<ThreadFsStatEntry> }` where `ThreadFsStatEntry` has `{ path, kind: "file" | "dir" | "missing", resolvedPath?: string }`.

- [ ] **Step 1: Add protocol response types in `protocol_responses.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs` (right after `ThreadFsImportResult`), add:

```rust
/// `thread/fs/statBatch` 单条路径的探测结果类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub enum ThreadFsStatKind {
    File,
    Dir,
    Missing,
}

/// `thread/fs/statBatch` 的单条结果。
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

/// `thread/fs/statBatch` 的响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsStatBatchResult {
    pub entries: Vec<ThreadFsStatEntry>,
}
```

Ensure `protocol.rs` re-exports `ThreadFsStatBatchResult`, `ThreadFsStatEntry`, and `ThreadFsStatKind` (matching `ThreadFsListResult`).

- [ ] **Step 2: Write failing unit tests in `rpc/thread/fs.rs`**

Add unit tests inside `#[cfg(test)] mod tests` in `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs`:

```rust
#[test]
fn parse_op_stat_batch_validates_paths_and_limit() {
    assert_eq!(
        parse_op(
            "thread/fs/statBatch",
            &json!({"paths": ["a.md"], "preferredWorktree": ".worktrees/feat-a"})
        )
        .unwrap(),
        FsOp::StatBatch {
            paths: vec!["a.md".into()],
            preferred_worktree: Some(".worktrees/feat-a".into()),
        }
    );
    assert!(parse_op("thread/fs/statBatch", &json!({})).is_err());
    let too_many: Vec<String> = (0..65).map(|i| format!("f{i}.md")).collect();
    assert!(parse_op("thread/fs/statBatch", &json!({"paths": too_many})).is_err());
}

#[test]
fn stat_batch_inner_classifies_and_maps_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/main.md"), "main").unwrap();

    // 1-level user worktree with .git file
    let wt1 = root.join(".worktrees/feat-a");
    std::fs::create_dir_all(wt1.join("docs")).unwrap();
    std::fs::write(wt1.join(".git"), "gitdir: ../../.git/worktrees/feat-a").unwrap();
    std::fs::write(wt1.join("docs/wt-only.md"), "wt").unwrap();
    std::fs::write(wt1.join("docs/main.md"), "wt-modified").unwrap();

    // 2-level driver worktree with .git file
    let wt2 = root.join(".worktrees/kanban/card-1");
    std::fs::create_dir_all(wt2.join("docs")).unwrap();
    std::fs::write(wt2.join(".git"), "gitdir: ../../../.git/worktrees/card-1").unwrap();
    std::fs::write(wt2.join("docs/kanban-only.md"), "k").unwrap();

    let res = stat_batch_inner(
        root,
        &[
            "docs/main.md".into(),
            "docs".into(),
            "docs/wt-only.md".into(),
            "docs/kanban-only.md".into(),
            ".worktrees/deleted-wt/docs/main.md".into(),
            ".worktrees/kanban/deleted-card/docs/main.md".into(),
            "../escape.md".into(),
            "docs/nope.md".into(),
        ],
        None,
    );
    assert_eq!(res.entries[0].kind, ThreadFsStatKind::File);
    assert_eq!(res.entries[0].resolved_path, None);
    assert_eq!(res.entries[1].kind, ThreadFsStatKind::Dir);
    assert_eq!(res.entries[2].kind, ThreadFsStatKind::File);
    assert_eq!(
        res.entries[2].resolved_path.as_deref(),
        Some(".worktrees/feat-a/docs/wt-only.md")
    );
    assert_eq!(res.entries[3].kind, ThreadFsStatKind::File);
    assert_eq!(
        res.entries[3].resolved_path.as_deref(),
        Some(".worktrees/kanban/card-1/docs/kanban-only.md")
    );
    assert_eq!(res.entries[4].kind, ThreadFsStatKind::File);
    assert_eq!(res.entries[4].resolved_path.as_deref(), Some("docs/main.md"));
    assert_eq!(res.entries[5].kind, ThreadFsStatKind::File);
    assert_eq!(res.entries[5].resolved_path.as_deref(), Some("docs/main.md"));
    assert_eq!(res.entries[6].kind, ThreadFsStatKind::Missing);
    assert_eq!(res.entries[7].kind, ThreadFsStatKind::Missing);

    // With preferredWorktree, modified file in worktree takes precedence over main
    let pref = stat_batch_inner(root, &["docs/main.md".into()], Some(".worktrees/feat-a"));
    assert_eq!(pref.entries[0].kind, ThreadFsStatKind::File);
    assert_eq!(
        pref.entries[0].resolved_path.as_deref(),
        Some(".worktrees/feat-a/docs/main.md")
    );
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(stat_batch)'`
Expected: FAIL (compile error: `StatBatch` and `stat_batch_inner` not defined).

- [ ] **Step 4: Implement `thread/fs/statBatch` in `rpc/thread/fs.rs` and update baseline**

1. Add `pub(crate) const MAX_STAT_BATCH_PATHS: usize = 64;` and `const MAX_DISCOVERED_WORKTREES: usize = 64;`.
2. Add `"thread/fs/statBatch"` to `owns(method)` and `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`.
3. Add `StatBatch { paths: Vec<String>, preferred_worktree: Option<String> }` to `FsOp`, parse in `parse_op`, and dispatch in `run_op`.
4. Implement `discover_worktree_roots(root: &Path) -> Vec<String>` checking `.worktrees/` at depth 1 and depth 2 for `.git` files (capped at `MAX_DISCOVERED_WORKTREES`), and `stat_batch_inner(root, paths, preferred_worktree)` implementing the 5-step resolution order from Spec §3.1 (checking `preferred_worktree`, direct `<cwd>/<path>`, `.worktrees/` fallback picking latest `mtime`, and `.worktrees/` prefix-strip fallback for 1-level and 2-level prefixes).

- [ ] **Step 5: Run tests and regenerate TypeScript bindings**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(stat_batch) | test(thread_methods_baseline) | test(export_bindings)'
```
Expected: PASS, and `desktop/src/lib/generated/ThreadFsStatKind.ts`, `ThreadFsStatEntry.ts`, `ThreadFsStatBatchResult.ts` are generated.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/generated/
git commit -m "feat(app-server): add thread/fs/statBatch RPC with worktree mapping"
```

---

### Task 2: Frontend Path Parser, Inline-Code Heuristic & URL Transform

**Files:**
- Create: `desktop/src/lib/workspaceFileLink.ts`
- Create: `desktop/src/lib/workspaceFileLink.test.ts`

**Interfaces:**
- Consumes: `Item` type from `desktop/src/lib/generated/Item.ts`.
- Produces:
  - `ParsedWorkspaceFileRef { relPath: string; line?: number }`
  - `parseMarkdownFileHref(rawHref: string, opts: { workspaceRoot: string | null; baseDir?: string }): ParsedWorkspaceFileRef | null`
  - `parseInlineCodeFileRef(rawText: string, opts: { workspaceRoot: string | null; baseDir?: string }): ParsedWorkspaceFileRef | null`
  - `markdownUrlTransform(url: string): string`
  - `derivePreferredWorktreeFromItems(items: ReadonlyArray<unknown>, workspaceRoot: string | null): string | null`
  - `dirNameOf(relPath: string): string`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/workspaceFileLink.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import {
  derivePreferredWorktreeFromItems,
  dirNameOf,
  markdownUrlTransform,
  parseInlineCodeFileRef,
  parseMarkdownFileHref,
} from "./workspaceFileLink";

describe("markdownUrlTransform", () => {
  it("preserves http(s), file:, relative paths, and filename:line", () => {
    expect(markdownUrlTransform("https://example.com")).toBe("https://example.com");
    expect(markdownUrlTransform("file:///Users/a/repo/spec.md")).toBe("file:///Users/a/repo/spec.md");
    expect(markdownUrlTransform("docs/spec.md")).toBe("docs/spec.md");
    expect(markdownUrlTransform("CLAUDE.md:42")).toBe("CLAUDE.md:42");
    expect(markdownUrlTransform("src/App.tsx:10:5")).toBe("src/App.tsx:10:5");
  });

  it("blocks dangerous schemes", () => {
    expect(markdownUrlTransform("javascript:alert(1)")).toBe("");
    expect(markdownUrlTransform("data:text/html,hi")).toBe("");
    expect(markdownUrlTransform("vbscript:msgbox(1)")).toBe("");
  });
});

describe("parseMarkdownFileHref", () => {
  const root = "/Users/dev/yi-agent";

  it("normalizes relative, baseDir, anchor, and line suffix", () => {
    expect(parseMarkdownFileHref("docs/spec.md", { workspaceRoot: root })).toEqual({
      relPath: "docs/spec.md",
    });
    expect(
      parseMarkdownFileHref("./plan.md#section-1", {
        workspaceRoot: root,
        baseDir: "docs/superpowers",
      }),
    ).toEqual({ relPath: "docs/superpowers/plan.md" });
    expect(
      parseMarkdownFileHref("../App.tsx:42:3", {
        workspaceRoot: root,
        baseDir: "desktop/src/components",
      }),
    ).toEqual({ relPath: "desktop/src/App.tsx", line: 42 });
  });

  it("strips file:// and workspaceRoot absolute prefixes", () => {
    expect(
      parseMarkdownFileHref("file:///Users/dev/yi-agent/docs/a%20b.md", { workspaceRoot: root }),
    ).toEqual({ relPath: "docs/a b.md" });
    expect(
      parseMarkdownFileHref("/Users/dev/yi-agent/CLAUDE.md:12", { workspaceRoot: root }),
    ).toEqual({ relPath: "CLAUDE.md", line: 12 });
    expect(
      parseMarkdownFileHref("/Users/dev/other/CLAUDE.md", { workspaceRoot: root }),
    ).toBeNull();
  });

  it("rejects http(s), dangerous schemes, and escaping ..", () => {
    expect(parseMarkdownFileHref("https://example.com/a.md", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("javascript:alert(1)", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("../../etc/passwd", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("#only-anchor", { workspaceRoot: root })).toBeNull();
  });
});

describe("parseInlineCodeFileRef", () => {
  const root = "/Users/dev/yi-agent";

  it("accepts workspace file paths and known root filenames", () => {
    expect(parseInlineCodeFileRef("docs/superpowers/specs/foo.md", { workspaceRoot: root })).toEqual({
      relPath: "docs/superpowers/specs/foo.md",
    });
    expect(parseInlineCodeFileRef("CLAUDE.md", { workspaceRoot: root })).toEqual({
      relPath: "CLAUDE.md",
    });
    expect(parseInlineCodeFileRef("src/App.tsx:88", { workspaceRoot: root })).toEqual({
      relPath: "src/App.tsx",
      line: 88,
    });
  });

  it("rejects commands, npm scopes, dates, ratios, and urls", () => {
    expect(parseInlineCodeFileRef("@tauri-apps/plugin-opener", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("2026/12/30", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("1/2", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("git status", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("https://a.com/b.md", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("docs/superpowers/", { workspaceRoot: root })).toBeNull();
  });
});

describe("derivePreferredWorktreeFromItems & dirNameOf", () => {
  it("extracts latest worktree prefix from write/edit tool calls", () => {
    const items = [
      { type: "toolCall", name: "write", arguments: { path: ".worktrees/feat-a/docs/spec.md" } },
      { type: "toolCall", name: "edit", arguments: { path: "/Users/dev/repo/.worktrees/kanban/c1/a.rs" } },
    ];
    expect(derivePreferredWorktreeFromItems(items, "/Users/dev/repo")).toBe(
      ".worktrees/kanban/c1",
    );
    expect(dirNameOf("docs/superpowers/spec.md")).toBe("docs/superpowers");
    expect(dirNameOf("CLAUDE.md")).toBe("");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/workspaceFileLink.test.ts`
Expected: FAIL (module not found).

- [ ] **Step 3: Implement `desktop/src/lib/workspaceFileLink.ts`**

Implement `markdownUrlTransform`, `parseMarkdownFileHref`, `parseInlineCodeFileRef`, `derivePreferredWorktreeFromItems`, and `dirNameOf` strictly matching the Spec §3.2 rules.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/workspaceFileLink.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/workspaceFileLink.ts desktop/src/lib/workspaceFileLink.test.ts
git commit -m "feat(desktop): add workspace file link parser and urlTransform"
```

---

### Task 3: Frontend `statThreadPaths` Wrapper & Batched Existence Store

**Files:**
- Modify: `desktop/src/lib/threadFs.ts`
- Create: `desktop/src/lib/workspaceFileStat.ts`
- Create: `desktop/src/lib/workspaceFileStat.test.ts`

**Interfaces:**
- Consumes: `RpcCall`, generated `ThreadFsStatBatchResult` / `ThreadFsStatEntry` / `ThreadFsStatKind`.
- Produces:
  - `statThreadPaths(call: RpcCall, threadId: string, paths: string[], preferredWorktree?: string | null): Promise<ThreadFsStatBatchResult>` in `threadFs.ts`.
  - `WorkspaceFileStatStore` class / factory `createWorkspaceFileStatStore(call: RpcCall)` with:
    - `subscribe(key: string, listener: () => void): () => void`
    - `getSnapshot(threadId: string, relPath: string, preferredWorktree: string | null): ThreadFsStatEntry | null`
    - `ensureChecked(threadId: string, relPath: string, preferredWorktree: string | null): void`
    - `invalidateMissing(threadId: string): void`
    - `markMissing(threadId: string, relPath: string): void`
    - `dispose(): void`

- [ ] **Step 1: Add `statThreadPaths` to `desktop/src/lib/threadFs.ts`**

Import `ThreadFsStatBatchResult` from `./generated/ThreadFsStatBatchResult` and add:

```ts
export async function statThreadPaths(
  call: RpcCall,
  threadId: string,
  paths: string[],
  preferredWorktree?: string | null,
): Promise<ThreadFsStatBatchResult> {
  if (paths.length === 0) return { entries: [] };
  const params: Record<string, unknown> = { threadId, paths };
  if (preferredWorktree) params.preferredWorktree = preferredWorktree;
  return callThreadFs<ThreadFsStatBatchResult>(call, "thread/fs/statBatch", params);
}
```

- [ ] **Step 2: Write failing tests in `desktop/src/lib/workspaceFileStat.test.ts`**

Test:
1. Debounces multiple `ensureChecked` calls within 150ms into a single `thread/fs/statBatch` RPC.
2. Chunks > 64 paths into batches of 64.
3. Deduplicates in-flight requests and caches hits within 30s TTL.
4. `invalidateMissing(threadId)` clears only `"missing"` entries (keeps `"file"` entries) and notifies subscribers.
5. Method-not-found (`code: -32601`) disables future RPCs silently without throwing.

- [ ] **Step 3: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/workspaceFileStat.test.ts`
Expected: FAIL.

- [ ] **Step 4: Implement `desktop/src/lib/workspaceFileStat.ts`**

Implement `createWorkspaceFileStatStore` with per-key listener sets so `useSyncExternalStore` only re-renders nodes whose specific path changed.

- [ ] **Step 5: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/workspaceFileStat.test.ts`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/threadFs.ts desktop/src/lib/workspaceFileStat.ts desktop/src/lib/workspaceFileStat.test.ts
git commit -m "feat(desktop): add debounced workspace file stat store"
```

---

### Task 4: `WorkspaceFileOpenerContext` & `MarkdownText` Clickable File Links

**Files:**
- Create: `desktop/src/contexts/WorkspaceFileOpenerContext.tsx`
- Modify: `desktop/src/components/MarkdownText.tsx`
- Modify: `desktop/src/components/MarkdownText.test.tsx`

**Interfaces:**
- Consumes: `workspaceFileLink.ts`, `workspaceFileStat.ts`.
- Produces:
  - `WorkspaceFileOpenerProvider` and `useOptionalWorkspaceFileOpener()` in `WorkspaceFileOpenerContext.tsx`.
  - Updated `MarkdownText({ text, query, baseDir })` rendering verified workspace file links (both `a` and inline `code`, skipping `pre > code`).

- [ ] **Step 1: Create `desktop/src/contexts/WorkspaceFileOpenerContext.tsx`**

```tsx
import { createContext, useContext, type ReactNode } from "react";
import type { WorkspaceFileStatStore } from "../lib/workspaceFileStat";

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

const WorkspaceFileOpenerContext = createContext<WorkspaceFileOpener | null>(null);

export function WorkspaceFileOpenerProvider({
  value,
  children,
}: {
  value: WorkspaceFileOpener | null;
  children: ReactNode;
}) {
  return (
    <WorkspaceFileOpenerContext.Provider value={value}>
      {children}
    </WorkspaceFileOpenerContext.Provider>
  );
}

export function useOptionalWorkspaceFileOpener(): WorkspaceFileOpener | null {
  return useContext(WorkspaceFileOpenerContext);
}
```

- [ ] **Step 2: Write failing tests in `desktop/src/components/MarkdownText.test.tsx`**

Add a `describe("MarkdownText workspace file links", ...)` suite covering:
1. Verified Markdown link `[Spec](docs/spec.md)` renders clickable element and calls `openFile("docs/spec.md", { line: undefined })`.
2. Remapped worktree link calls `openFile(".worktrees/feat-a/docs/spec.md", ...)` and sets `title` to resolved path.
3. `file:///repo/docs/spec.md` and `CLAUDE.md:42` links survive `urlTransform` and invoke `openFile` with `{ line: 42 }`.
4. Verified inline code `` `docs/spec.md` `` renders clickable `code[role="link"]` and opens on click/Enter; `missing` and `dir` stay inert `code` / `span`.
5. Fenced code block ```` ```\ndocs/spec.md\n``` ```` is NEVER linkified.
6. Without `WorkspaceFileOpenerProvider`, relative links stay inert `<span>` and inline code stays inert `<code>`.

- [ ] **Step 3: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/MarkdownText.test.tsx`
Expected: FAIL on the new workspace file link tests.

- [ ] **Step 4: Implement `MarkdownText.tsx` updates**

1. Add internal `InPreContext = createContext(false)` and wrap `pre` component to provide `true` so `code` inside fenced blocks skips linkification cleanly.
2. Add internal `BaseDirContext = createContext("")` populated by `MarkdownText`'s `baseDir = ""` prop (keep `components` object identity stable outside render so `ReactMarkdown` never remounts subtrees).
3. Pass `urlTransform={markdownUrlTransform}` to `<ReactMarkdown>`.
4. Update `ExternalLink` → `MarkdownLink` and add `MarkdownCode` using `useOptionalWorkspaceFileOpener()` + `useSyncExternalStore` on `statStore` + `useEffect(() => statStore.ensureChecked(...))`.
5. Include `prev.baseDir === next.baseDir` in `MarkdownText`'s `memo` comparator.

- [ ] **Step 5: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/MarkdownText.test.tsx`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/contexts/WorkspaceFileOpenerContext.tsx desktop/src/components/MarkdownText.tsx desktop/src/components/MarkdownText.test.tsx
git commit -m "feat(desktop): render verified workspace file links in MarkdownText"
```

---

### Task 5: Tab Live-Refresh, Document-Internal Links, and Code Line Jump

**Files:**
- Modify: `desktop/src/hooks/useWorkspaceTabs.ts`
- Modify: `desktop/src/hooks/useWorkspaceTabs.test.ts`
- Modify: `desktop/src/components/files/FileTabView.tsx`
- Modify: `desktop/src/components/files/FileTabView.test.tsx`
- Modify: `desktop/src/components/files/MarkdownFileView.tsx`
- Modify: `desktop/src/components/files/CodeFileView.tsx`
- Modify: `desktop/src/components/files/CodeFileView.test.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`

**Interfaces:**
- Consumes: `dirNameOf` from `workspaceFileLink.ts`.
- Produces:
  - `OpenFileTabOptions { preview?: boolean; line?: number; refreshIfOpen?: boolean }`
  - `UseWorkspaceTabsResult.refreshActiveFileTab: () => void`
  - `FileTabView` props `reloadNonce?: number`, `jumpLine?: { line: number; nonce: number }`
  - `MarkdownFileView` prop `path?: string` (derives `baseDir` for `MarkdownText`)
  - `CodeFileView` prop `jumpLine?: { line: number; nonce: number }`

- [ ] **Step 1: Write failing tests in `useWorkspaceTabs.test.ts`, `FileTabView.test.tsx`, and `CodeFileView.test.tsx`**

- In `useWorkspaceTabs.test.ts`: verify `openFileTab(state, "docs/spec.md", { refreshIfOpen: true, line: 12 })` on an existing tab increments `reloadNonce` and sets `jumpLine.line = 12`; verify `refreshActiveFileTab()` bumps `reloadNonce` only when the active tab is a `file` tab.
- In `FileTabView.test.tsx`: verify incrementing `reloadNonce` while clean silently reloads updated content without flashing loading state, and while `dirty` preserves user draft and displays conflict banner when `modifiedMs` changed.
- In `CodeFileView.test.tsx`: verify passing `jumpLine={{ line: 3, nonce: 1 }}` marks line 3 with `data-highlighted-line="true"` and calls `scrollIntoView`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts src/components/files/FileTabView.test.tsx src/components/files/CodeFileView.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `useWorkspaceTabs`, `FileTabView`, `MarkdownFileView`, `CodeFileView`, and `ThreadDetailPanel`**

1. Update `useWorkspaceTabs.ts` with `reloadNonce`, `jumpLine`, `refreshIfOpen`, `line`, and `refreshActiveFileTab`.
2. Update `FileTabView.tsx` to handle `reloadNonce` via silent background `readThreadTextFile` (updating cleanly when `!dirty`, setting `conflict = true` when `dirty` and `modifiedMs` differs), pass `path` to `MarkdownFileView`, and pass `jumpLine` to `CodeFileView`.
3. Update `MarkdownFileView.tsx` to compute `baseDir = path ? dirNameOf(path) : ""` and pass `<MarkdownText text={draft} baseDir={baseDir} />`.
4. Update `CodeFileView.tsx` to attach `data-line-num={index + 1}`, scroll target line into view on `jumpLine` change, and highlight it for 2 seconds (`data-highlighted-line="true"` + subtle accent background).
5. Forward `tab.reloadNonce` and `tab.jumpLine` from `ThreadDetailPanel.tsx` to `FileTabView`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts src/components/files/FileTabView.test.tsx src/components/files/CodeFileView.test.tsx src/components/ThreadDetailPanel.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useWorkspaceTabs.ts desktop/src/hooks/useWorkspaceTabs.test.ts desktop/src/components/files/FileTabView.tsx desktop/src/components/files/FileTabView.test.tsx desktop/src/components/files/MarkdownFileView.tsx desktop/src/components/files/CodeFileView.tsx desktop/src/components/files/CodeFileView.test.tsx desktop/src/components/ThreadDetailPanel.tsx
git commit -m "feat(desktop): add silent file tab refresh, doc-internal links, and line jump"
```

---

### Task 6: Default Dot-Prefixed Folders Visible in `FileExplorerPane`

**Files:**
- Modify: `desktop/src/components/files/FileExplorerPane.tsx`
- Modify: `desktop/src/components/files/FileExplorerPane.test.tsx`

**Interfaces:**
- Consumes: `localStorage` key `"yi-agent.files.showHidden"`.
- Produces: `FileExplorerPane` defaults `includeHidden` to `true`, persists user toggle, and adds `data-fs-hidden="true"` + subtle dimming class on dot-prefixed entries.

- [ ] **Step 1: Update/add failing tests in `FileExplorerPane.test.tsx`**

Update existing tests that assumed `includeHidden` started as `false` (or explicitly set localStorage where testing the hidden state), and add tests verifying:
1. Initial `thread/fs/list` call passes `includeHidden: true` when `localStorage` has no stored preference.
2. Toggling the hidden-files button saves `"false"` to `localStorage` and re-mounts respect the persisted value.
3. Rows whose name starts with `.` (e.g., `.worktrees`) carry `data-fs-hidden="true"`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `FileExplorerPane.tsx` changes**

Add `SHOW_HIDDEN_STORAGE_KEY = "yi-agent.files.showHidden"`, safe `loadShowHidden()` (defaults `true`) / `saveShowHidden(value)`, initialize `includeHidden` via `useState(loadShowHidden)`, persist on toggle, and add `data-fs-hidden={entry.name.startsWith(".") ? "true" : undefined}` plus `opacity-75` when not active/drop-target.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/files/FileExplorerPane.tsx desktop/src/components/files/FileExplorerPane.test.tsx
git commit -m "feat(desktop): show dot-prefixed entries by default in file explorer"
```

---

### Task 7: Wire `WorkspaceFileOpenerProvider` in `MainLayout` & System Prompt Guidance

**Files:**
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`
- Modify: `docs/project-management/` (record completed feature per `CLAUDE.md`)

**Interfaces:**
- Consumes: `WorkspaceFileOpenerProvider`, `createWorkspaceFileStatStore`, `derivePreferredWorktreeFromItems`, `workspaceTabs.openFileTab`, `workspaceTabs.refreshActiveFileTab`, `sess.setPanelOpen`.
- Produces: End-to-end clickable workspace document links across desktop chat, subagent traces, and right-sidebar Markdown preview.

- [ ] **Step 1: Wire `WorkspaceFileOpenerProvider` in `MainLayout.tsx`**

1. Create a memoized `statStore = useMemo(() => createWorkspaceFileStatStore(seams.rpcCall), [seams.rpcCall])` with cleanup `useEffect(() => () => statStore.dispose(), [statStore])`.
2. Compute `preferredWorktree = useMemo(() => derivePreferredWorktreeFromItems(transcriptItems, workspaceRoot), [transcriptItems, workspaceRoot])`.
3. When the active thread transitions from running to idle (turn finished), call `statStore.invalidateMissing(sess.currentId)` and `workspaceTabs.refreshActiveFileTab()`.
4. Construct `fileOpener = useMemo(...)` returning `null` when `!sess.currentId || isMobile`, otherwise `{ threadId: sess.currentId, workspaceRoot, preferredWorktree, statStore, openFile }`, where `openFile` calls `sess.setPanelOpen(true)` and `workspaceTabs.openFileTab(relPath, { preview: false, line: options?.line, refreshIfOpen: true })`.
5. Wrap the main workspace body (covering `ChatView` and `ThreadDetailPanel`) in `<WorkspaceFileOpenerProvider value={fileOpener}>`.

- [ ] **Step 2: Add concise Markdown link guidance to `yi-agent-core/src/system_prompt.rs`**

Add a single concise sentence in the base system prompt's response-style guidelines instructing the model: when delivering or referencing workspace documents (such as specs, plans, or source files), prefer relative Markdown links like `[title](docs/superpowers/specs/...)` so desktop users can open them directly in the right sidebar.

- [ ] **Step 3: Run full frontend & Rust verification**

Run:
```bash
cd desktop && npm run typecheck && npm test
cd ../yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: All checks and tests PASS.

- [ ] **Step 4: Update `docs/project-management/` and commit**

Record the completed feature in the relevant `docs/project-management/` module file and `README.md` counts, then commit:

```bash
git add desktop/src/components/MainLayout.tsx yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs docs/project-management/
git commit -m "feat(desktop,core): wire workspace file opener and prompt guidance"
```
