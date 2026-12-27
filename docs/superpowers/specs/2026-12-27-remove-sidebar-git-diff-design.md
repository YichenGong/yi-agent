# Remove Sidebar Git Diff Feature Design

**Date:** 2026-12-27
**Status:** Approved

## Context

The right-hand session detail panel (`ThreadDetailPanel`) currently hosts a Git Diff tab (`GitDiffView`), backed by `thread/diff/read` and `thread/view/read` RPCs, a model-callable `show_git_diff` tool (`ui/gitDiff/focus` notification + `ViewFrames` in-memory store), `ThreadMeta.anchor_sha`, and the bundled `git-diff-review` system skill.

In practice the sidebar Git Diff tab provides limited value compared to dedicated git tools / editors while carrying significant maintenance surface across frontend, Tauri native menu, app-server RPC/watcher/driver plumbing, model tool registration, and system skills.

## Goal

Completely remove the sidebar Git Diff feature across all layers — desktop UI, Tauri menu/shortcuts, app-server RPC/protocol/tool/metadata, and bundled system skills — leaving no orphan tools, RPC methods, generated types, CSS tokens, or stale `.system/git-diff-review/` files on upgraded user machines.

## Scope & Decisions

### 1. Backend (`yi-agent-app-server`, `yi-agent`)

- **Delete Git Diff implementation and tool modules:**
  - `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/git_diff_tool.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/diff_read.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/git_diff_watcher_tests.rs`
  - Remove module declarations from `src/lib.rs`, `src/rpc/thread/content/mod.rs`, and `src/server.rs`.
- **Remove RPC endpoints:**
  - Remove `thread/diff/read` and `thread/view/read` handling and ownership declarations in `src/rpc/thread/content/mod.rs`.
  - Remove `thread/diff/read` and `thread/view/read` from `src/rpc/thread_methods_baseline.txt`.
- **Remove protocol types and notifications:**
  - Remove `Notification::UiGitDiffFocus` (`ui/gitDiff/focus`) from `src/protocol.rs` (variant + `thread_id()` arm).
  - Remove `DiffTextResult` and its camelCase test from `src/protocol_responses.rs`.
  - Delete obsolete ts-rs generated files from `desktop/src/lib/generated/`: `CommitInfo.ts`, `FileStat.ts`, `ThreadDiffResult.ts`, `DiffTextResult.ts`.
  - Re-run `export_bindings` (`cargo nextest run --all-features -p yi-agent-app-server export_bindings`) so `Notification.ts` and `NotificationEnvelope.ts` drop `ui/gitDiff/focus`, and remove the 4 re-exports from `desktop/src/lib/protocol.ts`.
- **Remove runtime plumbing & tool registration:**
  - Remove `ShowGitDiffTool` registration in `src/server/assembly.rs`.
  - Remove `ViewFrames` type alias and `RuntimeAttachments.{git_diff, view_frames}` in `src/server.rs`.
  - Remove `pump_git_diff_notifications` in `src/server/transport/notifications.rs` and its spawn/cloning in `src/server/transport/mod.rs`, `src/server/transport/scoped.rs`, `src/ws.rs`, and `src/server/driver/single_project.rs`.
  - Remove `git_diff_handle` and `view_frames` from `AppState` (`src/rpc/mod.rs`), `view_frames` cleanup from `src/rpc/thread/lifecycle/delete.rs`, and all pass-through parameters/fields in `src/server/driver/{lead_actions,launcher,peer_actions,tick}.rs`, `src/server/turn/start.rs`, `src/server/thread_index.rs`, `src/server/driver_resume.rs`, and `src/rpc/thread/lifecycle/{resume,mod}.rs`.
- **Remove `ThreadMeta.anchor_sha`:**
  - Delete `anchor_sha: Option<String>` from `ThreadMeta` (`src/thread_store/meta.rs`) and all struct literals / assignments across `yi-agent-app-server` (`thread_store/{fork,policy,tests}.rs`, `rpc/thread/content/meta_cache.rs`, `protocol_responses.rs`, `server/session_driver_tests.rs`, `server/tests/*`) and `yi-agent` (`src/resume.rs`, `src/session_store.rs`).
  - **Backwards compatibility:** `ThreadMeta` does not use `#[serde(deny_unknown_fields)]`, so existing persisted thread metadata JSON files containing `"anchor_sha"` continue to deserialize cleanly by ignoring the unknown field. No data migration is required.
- **Dependencies:** `tempfile` in `yi-agent-app-server/Cargo.toml` is still used by `src/preview_snapshot.rs`, so no `Cargo.toml` dependency removal is needed.

### 2. Bundled System Skills (`yi-agent-skills`)

- Delete `yi-agent-rs/crates/yi-agent-skills/src/assets/git-diff-review/` (`SKILL.md`).
- Add explicit retired-skill cleanup in `install_system_skills(cache_root)` (`yi-agent-rs/crates/yi-agent-skills/src/system.rs`):
  - Define `const RETIRED_SYSTEM_SKILLS: &[&str] = &["git-diff-review"];`.
  - After installing active bundled skills, for each name in `RETIRED_SYSTEM_SKILLS`, if `cache_root.join(name)` exists, remove it via `std::fs::remove_dir_all` (ignoring `ErrorKind::NotFound`).
  - This ensures existing user machines automatically delete `~/.yi-agent/skills/.system/git-diff-review/` on next startup instead of continuing to advertise the removed `show_git_diff` tool to the model.
- Update `yi-agent-skills` unit tests (`src/system.rs`) and integration tests (`tests/integration.rs`):
  - Remove `git-diff-review` installation/discovery assertions (expected bundled skill count: 5 → 4).
  - Add a test verifying `install_system_skills` removes a pre-existing `<cache_root>/git-diff-review/SKILL.md` directory without touching active skills or user files.

### 3. Desktop UI & Tauri Native Menu (`desktop/`)

- **Delete Git Diff files:**
  - `desktop/src/components/GitDiffView.tsx`
  - `desktop/src/components/GitDiffView.test.tsx`
  - `desktop/src/hooks/useDiffState.ts`
  - `desktop/src/lib/gitDiff.ts`
  - `desktop/src/lib/gitDiff.test.ts`
  - `desktop/src/lib/viewFrame.ts`
  - `desktop/src/lib/viewFrame.test.ts`
- **Update `ThreadDetailPanel` and app state wiring:**
  - Narrow `Tab` union in `desktop/src/components/ThreadDetailPanel.tsx` and `desktop/src/hooks/useSessionState.ts` to `"subagents" | "processes" | "inference" | "preview"`.
  - Remove the Git Diff tab button, `<GitDiffView>` render branch, and `diffProps` prop from `ThreadDetailPanel.tsx`.
  - Remove `useDiffState` instantiation, `changeDetailTab` `"diff"` branch, `onOpenDetailTab` `"diff"` branch, and `diff` pass-throughs from `desktop/src/App.tsx`, `desktop/src/components/MainLayout.tsx`, `desktop/src/hooks/useSlotSwitching.ts`, `desktop/src/hooks/useThreadSelection.ts`, and `desktop/src/hooks/useThreadMutations.ts`.
  - Remove `ui/gitDiff/focus` handling and `diff` dependency from `desktop/src/hooks/useNotificationRouter.ts`, and remove `"ui/gitDiff/focus"` from the ignored list in `desktop/src/lib/threadStore.ts`.
  - Remove stub `diffProps` from browser fixtures: `desktop/scripts/browser/process-panel.tsx`, `desktop/scripts/browser/subagent-trace.tsx`, and `desktop/scripts/browser/live-stage.tsx`.
- **Keyboard shortcuts & native menu:**
  - Remove `"detail-tab-diff"` from `APP_SHORTCUT_ACTIONS` and `matchShortcutKeydown` in `desktop/src/lib/shortcuts.ts`.
  - Rebind `"detail-tab-processes"` from `Cmd/Ctrl+3` to `Cmd/Ctrl+2` (matching the visible tab order: 1 = Subagents, 2 = Processes), freeing `Cmd/Ctrl+3`.
  - Remove the `"detail-tab-diff"` case in `desktop/src/hooks/useAppShortcuts.ts`.
  - In `desktop/src-tauri/src/menu.rs`: remove `ID_DETAIL_TAB_DIFF` / "Git Diff Panel" menu item and mapping, and update `ID_DETAIL_TAB_PROCESSES` ("Processes Panel") accelerator from `CmdOrCtrl+3` to `CmdOrCtrl+2`.
- **Decouple `LivePreviewPanel`:**
  - Remove `onJumpToDiff` prop from `desktop/src/components/LivePreviewPanel.tsx` and its wiring in `App.tsx` / `MainLayout.tsx`.
  - Render `currentFiles` chips in `LivePreviewPanel.tsx` as non-interactive `<span>` badges (keeping `data-testid="preview-file-${file}"` and visual styling, removing click handler, `aria-label`, and `title` jump-to-diff text).
  - Update `desktop/src/components/LivePreviewPanel.test.tsx` accordingly.
- **Decouple `ProcessDetail` from `--diff-*` CSS tokens:**
  - Replace the two `bg-diff-del-bg` usages in `desktop/src/components/ProcessDetail.tsx` (failed-start banner and kill button hover) with `bg-stop-bg` (already defined in both dark and light themes in `desktop/src/index.css` as the soft danger background).
  - Update `desktop/src/components/ProcessDetail.test.tsx` assertion from `.bg-diff-del-bg` to `.bg-stop-bg`.
  - Remove `--diff-add-bg`, `--diff-add-fg`, `--diff-del-bg`, `--diff-del-fg` and their `@theme inline` `--color-diff-*` mappings from `desktop/src/index.css`.
- **i18n cleanup:**
  - Remove the 22 `diff.*` keys from `desktop/src/lib/i18n/messages/en/cards.ts` and `desktop/src/lib/i18n/messages/zh/cards.ts`.
  - Remove `app.detail.tab.diff` and `app.preview.jumpToDiff` from `en/shell.ts` and `zh/shell.ts`.
  - Update `app.preview.guide.step3Body` in `en/shell.ts` and `zh/shell.ts` to drop the "click files to open Git Diff" / "点击文件名跳 Git Diff" clause.

### 4. Project Management Docs

- Update `docs/project-management/desktop.md`, `docs/project-management/yi-agent-app-server.md`, and `docs/project-management/yi-agent-skills.md` (plus `docs/project-management/README.md` if counts change) to record that the sidebar Git Diff feature / `show_git_diff` / `git-diff-review` have been retired.

## Verification Criteria

1. **Zero stray references:** `rg` across `desktop/` and `yi-agent-rs/` finds no remaining references to `show_git_diff`, `git-diff-review` (except `RETIRED_SYSTEM_SKILLS` and its cleanup test), `thread/diff/read`, `thread/view/read`, `ui/gitDiff/focus`, `GitDiffView`, `useDiffState`, `detail-tab-diff`, or `diff-del-bg` / `diff-add-bg`.
2. **Backend & protocol CI:** In `yi-agent-rs/`, `cargo fmt --all --check` and `just ci` pass completely (including `export_bindings` drift check, `desktop` typecheck, Tauri Rust tests, and all affected/workspace tests).
3. **Desktop frontend tests:** In `desktop/`, `npm test` and `npx tsc --noEmit` pass completely, including updated shortcut, i18n parity, `ThreadDetailPanel`, `ProcessDetail`, `LivePreviewPanel`, and `App` tests.
4. **Legacy compatibility verified by tests:**
   - Old `ThreadMeta` JSON containing `"anchor_sha": "abc1234"` still deserializes cleanly without error.
   - `install_system_skills` deletes a pre-existing `<cache_root>/git-diff-review/` directory while keeping active bundled skills intact.
