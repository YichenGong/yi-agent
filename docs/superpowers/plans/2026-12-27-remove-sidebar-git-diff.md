# Remove Sidebar Git Diff Feature Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Completely remove the sidebar Git Diff feature across `yi-agent-skills`, `yi-agent-app-server`, `yi-agent`, `desktop/` (React + TypeScript + CSS + i18n), and `desktop/src-tauri/` (native menu), rebinding Processes Panel from `Cmd/Ctrl+3` to `Cmd/Ctrl+2` and auto-cleaning stale `.system/git-diff-review/` installs.

**Architecture:** The removal proceeds bottom-up along dependency boundaries so every task compiles and passes its own tests independently: (1) retire `git-diff-review` skill with disk cleanup, (2) strip `yi-agent-app-server` / `yi-agent` Git Diff modules, RPCs, `show_git_diff` tool, `anchor_sha`, and regenerate TS protocol bindings, (3) remove desktop Git Diff UI, hooks, CSS tokens, i18n keys, and decouple `LivePreviewPanel` / `ProcessDetail`, (4) update shortcuts & Tauri native menu (`Cmd/Ctrl+2` → Processes), and (5) update project-management docs and run full verification (`just ci` + `desktop` tests + stray-reference grep).

**Tech Stack:** Rust (`yi-agent-skills`, `yi-agent-app-server`, `yi-agent`, `desktop/src-tauri`), TypeScript / React / Tailwind CSS / Vitest (`desktop/`), `ts-rs` protocol codegen, `just ci`.

## Global Constraints

- Follow `CLAUDE.md` commit/CI rules: conventional commits (subject <= 72 chars), no `Co-Authored-By: Claude ...`, never modify `main` directly.
- `ThreadMeta` must remain backwards-compatible with existing persisted thread JSON files containing `"anchor_sha"` (no `deny_unknown_fields`, no data migration).
- `install_system_skills` must automatically remove `<cache_root>/git-diff-review/` on upgraded machines without touching active system skills or user skills.
- Processes Panel shortcut moves from `CmdOrCtrl+3` to `CmdOrCtrl+2` in both `desktop/src/lib/shortcuts.ts` and `desktop/src-tauri/src/menu.rs`; `CmdOrCtrl+3` is freed.
- Do not remove `tempfile` from `yi-agent-app-server/Cargo.toml` (still used by `src/preview_snapshot.rs`).
- Every task must run its targeted tests before committing; final verification must pass `cargo fmt --all`, `cd yi-agent-rs && just ci`, and `cd desktop && npm test`.

---

### Task 1: Retire `git-diff-review` system skill and add stale-directory cleanup

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-skills/src/assets/git-diff-review/SKILL.md` (and parent directory)
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/system.rs`
- Modify: `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs`

**Interfaces:**
- Produces: `install_system_skills(cache_root: &Path) -> std::io::Result<()>` installs the 4 active system skills and removes any directory listed in `RETIRED_SYSTEM_SKILLS` (`&["git-diff-review"]`).

- [ ] **Step 1: Delete the bundled `git-diff-review` asset directory**

```bash
rm -rf yi-agent-rs/crates/yi-agent-skills/src/assets/git-diff-review
```

- [ ] **Step 2: Add retired-skill cleanup and unit test in `yi-agent-skills/src/system.rs`**

In `yi-agent-rs/crates/yi-agent-skills/src/system.rs`:
1. Add constant near `ASSETS_DIR`:
```rust
/// System skills that were bundled in earlier releases and have since been removed.
/// `install_system_skills` deletes these directories from `cache_root` so upgraded
/// installations do not keep advertising removed tools to the model.
const RETIRED_SYSTEM_SKILLS: &[&str] = &["git-diff-review"];
```
2. At the end of `install_system_skills(cache_root: &Path)` (before `Ok(())`), remove retired directories:
```rust
    for name in RETIRED_SYSTEM_SKILLS {
        let stale_dir = cache_root.join(name);
        match std::fs::remove_dir_all(&stale_dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
```
3. In `#[cfg(test)] mod tests`:
   - Remove the two obsolete tests `installs_the_git_diff_review_skill` and the command-teaching test for `git-diff-review/SKILL.md`.
   - Add a test verifying stale cleanup:
```rust
    #[test]
    fn removes_retired_git_diff_review_skill() {
        let tmp = TempDir::new().unwrap();
        let stale_dir = tmp.path().join("git-diff-review");
        std::fs::create_dir_all(&stale_dir).unwrap();
        std::fs::write(stale_dir.join("SKILL.md"), "old skill").unwrap();

        install_system_skills(tmp.path()).unwrap();

        assert!(!stale_dir.exists());
        assert!(tmp.path().join("skill-creator/SKILL.md").is_file());
    }
```

- [ ] **Step 3: Update integration test in `yi-agent-skills/tests/integration.rs`**

In `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs`:
- Remove `assert!(system_root.join("git-diff-review/SKILL.md").is_file());`
- Change `assert_eq!(skills.len(), 5, ...)` to `assert_eq!(skills.len(), 4, "expected exactly 4 bundled skills");`
- Remove `assert!(names.contains(&"git-diff-review"), ...);` and add `assert!(!names.contains(&"git-diff-review"), "git-diff-review should be retired");`.

- [ ] **Step 4: Run `yi-agent-skills` tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-skills`
Expected: PASS (all unit and integration tests green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-skills
git commit -m "refactor(skills): retire git-diff-review system skill and clean stale installs"
```

---

### Task 2: Remove Git Diff modules, RPCs, `show_git_diff` tool, `anchor_sha`, and regenerate TS bindings

**Files:**
- Delete:
  - `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/git_diff_tool.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/diff_read.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/git_diff_watcher_tests.rs`
  - `desktop/src/lib/generated/CommitInfo.ts`
  - `desktop/src/lib/generated/FileStat.ts`
  - `desktop/src/lib/generated/ThreadDiffResult.ts`
  - `desktop/src/lib/generated/DiffTextResult.ts`
- Modify (app-server & CLI):
  - `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/{mod,resume,delete}.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/{lead_actions,launcher,peer_actions,single_project,tick}.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/{mod,notifications,scoped}.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/{meta,fork,policy,tests}.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/session_driver_tests.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/{mod,assembly,lead,peer_messaging,process,thread_index,thread_lifecycle,transport}.rs`
  - `yi-agent-rs/crates/yi-agent/src/{resume,session_store}.rs`
- Regenerate / Modify (TS protocol):
  - `desktop/src/lib/generated/Notification.ts`
  - `desktop/src/lib/generated/NotificationEnvelope.ts`
  - `desktop/src/lib/protocol.ts`

**Interfaces:**
- Removes RPCs: `thread/diff/read`, `thread/view/read`.
- Removes Notification: `Notification::UiGitDiffFocus` (`ui/gitDiff/focus`).
- Removes Tool: `ShowGitDiffTool` (`show_git_diff`).
- Removes `ThreadMeta.anchor_sha` while preserving serde compatibility with old JSON files containing `"anchor_sha"`.

- [ ] **Step 1: Delete Git Diff Rust modules and obsolete generated TS files**

```bash
rm -f \
  yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/git_diff_tool.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/diff_read.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/server/git_diff_watcher_tests.rs \
  desktop/src/lib/generated/CommitInfo.ts \
  desktop/src/lib/generated/FileStat.ts \
  desktop/src/lib/generated/ThreadDiffResult.ts \
  desktop/src/lib/generated/DiffTextResult.ts
```

- [ ] **Step 2: Remove protocol variants, RPC handlers, and baseline entries**

1. `src/lib.rs`: remove `mod git_diff;` and `pub mod git_diff_tool;`.
2. `src/protocol.rs`: remove `Notification::UiGitDiffFocus { ... }` variant and its `thread_id()` match arm.
3. `src/protocol_responses.rs`: remove `DiffTextResult` struct and its camelCase serialization test; remove `anchor_sha` from any `ThreadMeta` test literal.
4. `src/rpc/thread/content/mod.rs`:
   - Remove `mod diff_read;`.
   - Remove `"thread/diff/read"` and `"thread/view/read"` from `owns()` and the `handle()` match.
   - Remove the entire `handle_view_read` helper block (`thread/view/read`).
5. `src/rpc/thread_methods_baseline.txt`: remove `thread/diff/read` and `thread/view/read` lines.

- [ ] **Step 3: Strip runtime plumbing (`GitDiffHandle`, `ViewFrames`, watcher, tool registration)**

1. `src/server.rs`: remove `pub(crate) type ViewFrames = ...;`, `RuntimeAttachments.{git_diff, view_frames}`, and `#[cfg(test)] mod git_diff_watcher_tests;`.
2. `src/server/transport/notifications.rs`: remove `pump_git_diff_notifications` and any unused imports.
3. `src/server/transport/mod.rs`, `src/server/transport/scoped.rs`, `src/ws.rs`, `src/server/driver/single_project.rs`: remove `GitDiffHandle::new()`, `ViewFrames` construction, `pump_git_diff_notifications` spawn, and `git_diff` / `view_frames` field/parameter threading.
4. `src/rpc/mod.rs`: remove `git_diff_handle` and `view_frames` from `AppState`.
5. `src/rpc/thread/lifecycle/delete.rs`: remove `view_frames` removal on thread delete.
6. `src/server/assembly.rs`: remove `git_diff` and `anchor_sha` arguments from `build_runtime_tooling` and remove `ShowGitDiffTool` registration.
7. `src/server/thread_index.rs`, `src/server/turn/start.rs`, `src/server/driver_resume.rs`, `src/rpc/thread/lifecycle/{resume,mod}.rs`, `src/server/driver/{lead_actions,launcher,peer_actions,tick}.rs`: remove `git_diff` / `view_frames` / `anchor_sha` / `session_anchor` arguments and fields.

- [ ] **Step 4: Remove `ThreadMeta.anchor_sha` and add legacy-JSON ignore test**

1. `src/thread_store/meta.rs`: delete `#[serde(default)] pub anchor_sha: Option<String>`.
2. Remove `anchor_sha` field from all `ThreadMeta` initializers in:
   - `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/{fork,policy,tests}.rs`
   - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs`
   - `yi-agent-rs/crates/yi-agent-app-server/src/server/session_driver_tests.rs`
   - `yi-agent-rs/crates/yi-agent/src/{resume,session_store}.rs`
3. In `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/tests.rs`, replace `old_meta_without_anchor_reads_as_none` with a backwards-compatibility test confirming legacy JSON containing `"anchor_sha": "deadbeef"` still deserializes cleanly into `ThreadMeta` without error.

- [ ] **Step 5: Update app-server test suites**

Update `src/server/tests/{mod,assembly,lead,peer_messaging,process,thread_index,thread_lifecycle,transport}.rs` and `src/server/session_driver_tests.rs`:
- Delete tests specifically targeting `thread/diff/read`, `thread/view/read`, `show_git_diff` registration, `anchor_sha` capture, and diff panic/timeout fallbacks.
- Remove `GitDiffHandle::new()` / `view_frames` / `anchor_sha` boilerplate from shared test harnesses.

- [ ] **Step 6: Regenerate TS protocol bindings and clean `desktop/src/lib/protocol.ts`**

1. Run `export_bindings` to update `Notification.ts` and `NotificationEnvelope.ts`:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server export_bindings
```
2. In `desktop/src/lib/protocol.ts`, remove the 4 re-exports:
   - `CommitInfo`
   - `FileStat`
   - `ThreadDiffResult`
   - `DiffTextResult`

- [ ] **Step 7: Run backend checks and tests**

```bash
cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent
```
Expected: PASS (all tests green, including `export_bindings` and `thread_methods_baseline` routing test).

- [ ] **Step 8: Commit**

```bash
git add yi-agent-rs desktop/src/lib/generated desktop/src/lib/protocol.ts
git commit -m "refactor(app-server): remove git diff RPCs, show_git_diff tool, and anchor_sha"
```

---

### Task 3: Remove Desktop Git Diff UI, hooks, CSS tokens, i18n keys, and decouple `LivePreviewPanel` / `ProcessDetail`

**Files:**
- Delete:
  - `desktop/src/components/GitDiffView.tsx`
  - `desktop/src/components/GitDiffView.test.tsx`
  - `desktop/src/hooks/useDiffState.ts`
  - `desktop/src/lib/gitDiff.ts`
  - `desktop/src/lib/gitDiff.test.ts`
  - `desktop/src/lib/viewFrame.ts`
  - `desktop/src/lib/viewFrame.test.ts`
- Modify:
  - `desktop/src/components/ThreadDetailPanel.tsx`
  - `desktop/src/components/ThreadDetailPanel.test.tsx`
  - `desktop/src/components/MainLayout.tsx`
  - `desktop/src/components/LivePreviewPanel.tsx`
  - `desktop/src/components/LivePreviewPanel.test.tsx`
  - `desktop/src/components/ProcessDetail.tsx`
  - `desktop/src/components/ProcessDetail.test.tsx`
  - `desktop/src/App.tsx`
  - `desktop/src/App.test.tsx`
  - `desktop/src/hooks/useSessionState.ts`
  - `desktop/src/hooks/useNotificationRouter.ts`
  - `desktop/src/hooks/useNotificationRouter.test.ts`
  - `desktop/src/hooks/useSlotSwitching.ts`
  - `desktop/src/hooks/useThreadSelection.ts`
  - `desktop/src/hooks/useThreadSelection.test.tsx`
  - `desktop/src/hooks/useThreadMutations.ts`
  - `desktop/src/hooks/useThreadMutations.test.tsx`
  - `desktop/src/lib/threadStore.ts`
  - `desktop/src/index.css`
  - `desktop/src/lib/i18n/messages/en/cards.ts`
  - `desktop/src/lib/i18n/messages/zh/cards.ts`
  - `desktop/src/lib/i18n/messages/en/shell.ts`
  - `desktop/src/lib/i18n/messages/zh/shell.ts`
  - `desktop/scripts/browser/process-panel.tsx`
  - `desktop/scripts/browser/subagent-trace.tsx`
  - `desktop/scripts/browser/live-stage.tsx`

**Interfaces:**
- Consumes: Task 2 regenerated `Notification.ts` / `NotificationEnvelope.ts` (without `ui/gitDiff/focus`) and `protocol.ts` (without diff types).
- Produces: `ThreadDetailPanel` `Tab` narrowed to `"subagents" | "processes" | "inference" | "preview"`; `ProcessDetail` uses `bg-stop-bg`; `LivePreviewPanel` renders file chips as read-only `<span>` badges without `onJumpToDiff`.

- [ ] **Step 1: Delete Git Diff frontend files**

```bash
rm -f \
  desktop/src/components/GitDiffView.tsx \
  desktop/src/components/GitDiffView.test.tsx \
  desktop/src/hooks/useDiffState.ts \
  desktop/src/lib/gitDiff.ts \
  desktop/src/lib/gitDiff.test.ts \
  desktop/src/lib/viewFrame.ts \
  desktop/src/lib/viewFrame.test.ts
```

- [ ] **Step 2: Decouple `ProcessDetail` and remove `--diff-*` CSS tokens**

1. In `desktop/src/components/ProcessDetail.tsx`:
   - Line ~292: replace `bg-diff-del-bg` with `bg-stop-bg` on the `backgroundReason` banner.
   - Line ~411: replace `hover:bg-diff-del-bg` with `hover:bg-stop-bg` on the Kill button.
2. In `desktop/src/components/ProcessDetail.test.tsx`:
   - Update `expect(container.querySelector(".bg-diff-del-bg")).toBeNull()` to `expect(container.querySelector(".bg-stop-bg")).toBeNull()`.
3. In `desktop/src/index.css`:
   - Remove `--diff-add-bg`, `--diff-add-fg`, `--diff-del-bg`, `--diff-del-fg` (and their explanatory comment block) from `:root`.
   - Remove `--diff-add-fg` and `--diff-del-fg` from `[data-theme="light"]`.
   - Remove `--color-diff-add-bg`, `--color-diff-add-fg`, `--color-diff-del-bg`, `--color-diff-del-fg` from `@theme inline`.

- [ ] **Step 3: Decouple `LivePreviewPanel` from `onJumpToDiff`**

1. In `desktop/src/components/LivePreviewPanel.tsx`:
   - Remove `onJumpToDiff` from props interface and component destructuring.
   - Replace the `<button ... onClick={onJumpToDiff}>` file chips with read-only `<span>` badges:
```tsx
{currentFiles.map((file) => (
  <span
    key={file}
    data-testid={`preview-file-${file}`}
    className="max-w-[12rem] truncate rounded-lg border border-line bg-surface px-2 py-0.5 font-mono text-[10px] text-fg-subtle"
  >
    {file}
  </span>
))}
```
2. In `desktop/src/components/LivePreviewPanel.test.tsx`:
   - Remove `onJumpToDiff` prop from test setup and update the file-chip test so it verifies the file badges render without jumping to Git Diff.

- [ ] **Step 4: Remove Git Diff tab from `ThreadDetailPanel`, `MainLayout`, `App`, hooks, and browser fixtures**

1. `desktop/src/components/ThreadDetailPanel.tsx`:
   - Remove `GitDiffView` import and `diffProps` prop.
   - Narrow `export type Tab = "subagents" | "processes" | "inference" | "preview";`.
   - Remove the Git Diff tab button and `{tab === "diff" && <GitDiffView ... />}` branch.
2. `desktop/src/hooks/useSessionState.ts`:
   - Narrow `detailTab` state type to `"subagents" | "processes" | "inference" | "preview"` and clean up the `ui/gitDiff/focus` comment.
3. `desktop/src/hooks/useNotificationRouter.ts`:
   - Remove `useDiffState` / `DiffState` import and `diff` dependency.
   - Remove the `case "ui/gitDiff/focus":` handler block.
   - Narrow `changeDetailTab` parameter type to `Tab`.
4. `desktop/src/lib/threadStore.ts`:
   - Remove `"ui/gitDiff/focus"` from the ignored notifications early-return check.
5. `desktop/src/hooks/useSlotSwitching.ts`, `useThreadSelection.ts`, `useThreadMutations.ts`:
   - Remove `diff` parameter/dependency and all `diff.resetThreadDiff()` calls.
6. `desktop/src/components/MainLayout.tsx`:
   - Remove `useDiffState` / `DiffState` imports and `model.diff`.
   - Remove `onJumpToDiff` from preview model.
   - Remove diff refresh on panel open (`if (detailTab === "diff") ...`) and remove `diffProps` passed to `<ThreadDetailPanel>`.
7. `desktop/src/App.tsx`:
   - Remove `useDiffState` import, hook call, `diff` pass-throughs, `diff.resetThreadDiff()` call, `changeDetailTab` `"diff"` branch, `onOpenDetailTab` `"diff"` branch, and preview `onJumpToDiff`.
8. `desktop/scripts/browser/{process-panel,subagent-trace,live-stage}.tsx`:
   - Remove stub `diffProps` blocks passed to `<ThreadDetailPanel>`.

- [ ] **Step 5: Clean i18n dictionaries (`en` & `zh`)**

1. `desktop/src/lib/i18n/messages/en/cards.ts` and `desktop/src/lib/i18n/messages/zh/cards.ts`:
   - Delete all 22 `diff.*` keys.
2. `desktop/src/lib/i18n/messages/en/shell.ts` and `desktop/src/lib/i18n/messages/zh/shell.ts`:
   - Delete `"app.detail.tab.diff"` and `"app.preview.jumpToDiff"`.
   - Update `"app.preview.guide.step3Body"`:
     - `en`: `"Each file change saves a snapshot. Scrub or auto-replay history, or return to LIVE anytime."`
     - `zh`: `"每次文件变更自动留快照，支持拖动进度条或自动回放历史画面，随时点「回到 LIVE」切回最新。"`

- [ ] **Step 6: Update affected frontend tests**

Update:
- `desktop/src/components/ThreadDetailPanel.test.tsx`: remove `diffProps` fixture and Git Diff tab assertions.
- `desktop/src/hooks/useNotificationRouter.test.ts`, `useThreadSelection.test.tsx`, `useThreadMutations.test.tsx`: remove `diff` stubs.
- `desktop/src/App.test.tsx`: remove Git Diff tab / `thread/diff/read` / `thread/view/read` / `ui/gitDiff/focus` tests while keeping non-diff detail panel tests (Subagents, Processes, panel open/close) intact.

- [ ] **Step 7: Verify TypeScript and Vitest (note: shortcut tests will be updated in Task 4)**

Run:
```bash
cd desktop && npx tsc --noEmit
```
Note: If `useAppShortcuts.ts` fails typecheck because `"diff"` is no longer in `Tab`, proceed directly to Task 4 before committing or combine Task 3 + Task 4 checks. (To keep every commit green, either update `useAppShortcuts.ts` in Task 4 and run full `npm test` after Task 4, OR fold Task 4 before committing if `tsc` requires `shortcuts` to match `Tab`.)

> **Ordering note for worker:** Because `desktop/src/hooks/useAppShortcuts.ts` calls `onOpenDetailTab("diff")` which is typed against `ThreadDetailPanel`'s `Tab`, complete Task 4 Step 1–3 before running `npx tsc --noEmit` and `npm test` if committing Task 3 & Task 4 separately is blocked by TS compilation, or update `shortcuts.ts` / `useAppShortcuts.ts` / `menu.rs` as Task 4 immediately after Step 6 and commit cleanly.

---

### Task 4: Remove `detail-tab-diff` shortcut/menu item and rebind Processes Panel to `CmdOrCtrl+2`

**Files:**
- Modify:
  - `desktop/src/lib/shortcuts.ts`
  - `desktop/src/lib/shortcuts.test.ts`
  - `desktop/src/hooks/useAppShortcuts.ts`
  - `desktop/src/hooks/useAppShortcuts.test.tsx`
  - `desktop/src/App.test.tsx`
  - `desktop/src-tauri/src/menu.rs`

**Interfaces:**
- Produces:
  - `APP_SHORTCUT_ACTIONS` drops `"detail-tab-diff"`.
  - `matchShortcutKeydown` maps `Cmd/Ctrl+1` → `"detail-tab-subagents"`, `Cmd/Ctrl+2` → `"detail-tab-processes"`, `Cmd/Ctrl+3` → `null`.
  - Tauri View menu removes "Git Diff Panel" and sets "Processes Panel" accelerator to `CmdOrCtrl+2`.

- [ ] **Step 1: Update `desktop/src/lib/shortcuts.ts` and `desktop/src/hooks/useAppShortcuts.ts`**

1. In `desktop/src/lib/shortcuts.ts`:
   - Remove `"detail-tab-diff"` from `APP_SHORTCUT_ACTIONS`.
   - In `matchShortcutKeydown`:
```ts
  if (key === "1" && !e.shiftKey) return "detail-tab-subagents";
  if (key === "2" && !e.shiftKey) return "detail-tab-processes";
```
   (Remove the `key === "3"` branch so `Cmd/Ctrl+3` returns `null`.)
2. In `desktop/src/hooks/useAppShortcuts.ts`:
   - Remove the `case "detail-tab-diff":` branch.

- [ ] **Step 2: Update `desktop/src-tauri/src/menu.rs`**

1. Remove `pub const ID_DETAIL_TAB_DIFF: &str = "detail-tab-diff";` and its match arm in `action_for_menu_id`.
2. Remove `let tab_diff = MenuItem::with_id(...)?;` and `&tab_diff,` from `view_submenu`.
3. Update `tab_processes` accelerator from `Some("CmdOrCtrl+3")` to `Some("CmdOrCtrl+2")`.
4. Update the unit test in `menu.rs` to drop `ID_DETAIL_TAB_DIFF`.

- [ ] **Step 3: Update shortcut & App tests**

1. `desktop/src/lib/shortcuts.test.ts`:
   - Remove `"detail-tab-diff"` assertions.
   - Assert `Cmd/Ctrl+2` → `"detail-tab-processes"` and `Cmd/Ctrl+3` → `null`.
2. `desktop/src/hooks/useAppShortcuts.test.tsx`:
   - Remove `"detail-tab-diff"` dispatch test; verify `Cmd+2` opens `"processes"`.
3. `desktop/src/App.test.tsx`:
   - Replace `"opens the detail panel on Git Diff with Cmd+2"` with a test asserting `Cmd+2` opens the detail panel on the Processes tab.

- [ ] **Step 4: Run desktop TypeScript, Vitest, and Tauri Rust tests**

```bash
cd desktop && npx tsc --noEmit && npm test
cd ../yi-agent-rs && just test-tauri-rust
```
Expected: All TypeScript checks, Vitest suites (including i18n parity & coverage tests), and Tauri Rust menu tests PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop
git commit -m "refactor(desktop): remove Git Diff tab and rebind Processes to Cmd+2"
```

---

### Task 5: Update project management docs and run full CI + stray-reference verification

**Files:**
- Modify:
  - `docs/project-management/desktop.md`
  - `docs/project-management/yi-agent-app-server.md`
  - `docs/project-management/yi-agent-skills.md`
  - `docs/project-management/README.md` (only if item counts change)

**Interfaces:**
- Consumes: All changes from Tasks 1–4.
- Produces: Up-to-date project-management records and verified green CI across the whole repository.

- [ ] **Step 1: Update project-management docs**

In `docs/project-management/{desktop,yi-agent-app-server,yi-agent-skills}.md`:
- Mark retired sidebar Git Diff / model-driven diff view / `git-diff-review` skill entries with `[-]` (per `CLAUDE.md` status rules: only `[x]` / `[ ]` / `[-]`, never `[~]`) and note their removal commit / verification command.
- Update `docs/project-management/README.md` counts if any checkbox totals changed.

- [ ] **Step 2: Run stray-reference grep check**

Run from repo root:
```bash
rg -n "show_git_diff|thread/diff/read|thread/view/read|ui/gitDiff/focus|GitDiffView|useDiffState|detail-tab-diff|diff-del-bg|diff-add-bg" desktop/ yi-agent-rs/
```
Expected: Zero matches (exit code 1).

Also verify `git-diff-review` only appears in `RETIRED_SYSTEM_SKILLS` and its cleanup tests:
```bash
rg -n "git-diff-review" desktop/ yi-agent-rs/
```
Expected: Matches only in `yi-agent-rs/crates/yi-agent-skills/src/system.rs` and `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs`.

- [ ] **Step 3: Format and run full CI**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test
```
Expected: `just ci` (including `fmt`, `clippy`, `test`, `ts-check` / `export_bindings` drift check, `desktop-typecheck`, `tauri-rust`, `secret-check`) and `desktop` `npm test` all PASS.

- [ ] **Step 4: Commit docs update**

```bash
git add docs/project-management
git commit -m "docs(pm): mark sidebar Git Diff feature as retired"
```
