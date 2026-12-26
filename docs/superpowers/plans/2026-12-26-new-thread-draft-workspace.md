# New Thread Draft State, Default Config Memory & Workspace Bubble Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Update desktop new-thread creation to enter a deferred draft state on the "开始构建你的想法" home screen, remember the last used permission mode / model / reasoning effort / workspace across sessions per environment slot, and display a rounded-rectangle workspace selector bubble aligned outside the top-left edge of the composer card.

**Architecture:** Extend backend `thread/start` to accept optional `permissionMode` and `reasoningEffort` (gracefully falling back on unsupported effort) and persist both in `ThreadMeta`. On the desktop frontend, add a per-slot `localStorage` defaults store (`newThreadDefaults.ts`), a standalone rounded-rectangle `WorkspaceBubble` component, draft-mode support in `ModelPicker`, and a `draftThread` state machine in `App`/`useThreadMutations`/`useComposerActions` that defers `thread/start` until the first message is sent while keeping workspace right-click pre-selection and real-time config memory.

**Tech Stack:** Rust (`yi-agent-app-server`), React + TypeScript + Tailwind CSS (`desktop`), Vitest + Testing Library, `cargo nextest`, `ui-screenshot` (headless Chrome).

## Global Constraints

- Spec file: `docs/superpowers/specs/2026-12-26-new-thread-draft-workspace-design.md`
- Never modify or commit directly on `main`; work in a worktree and verify with `cargo fmt --all` + `just ci` (in `yi-agent-rs/`) and `npm test` + `npm run typecheck` (in `desktop/`).
- Workspace bubble MUST be a **rounded rectangle** (`rounded-lg`, NOT `rounded-full` pill), positioned outside the top-left edge of the home composer card (`mb-2`, left-aligned with the composer card inside the same centered max-width wrapper).
- Workspace bubble ONLY renders in draft mode on the "开始构建你的想法" screen (not on existing threads).
- Permission mode, model choice, and reasoning effort defaults update in real time whenever changed in EITHER draft mode OR any existing thread, scoped per environment slot (`local` vs remote server id).
- Clicking sidebar "+ 新建会话" or pressing `Cmd/Ctrl+N` enters draft mode directly without opening a sidebar directory popover or calling `thread/start`.
- Right-clicking a workspace folder in the sidebar -> "新建会话" enters draft mode with `cwd` pre-selected to that workspace (still changeable via the bubble dropdown).
- Kanban guide "一键安装 Superpowers" keeps its direct `newThread(targetProject)` + prompt send behavior.
- Visual verification with `ui-screenshot` on both light and dark themes is required before completion.

---

### Task 1: Backend `thread/start` Support for `permissionMode` and `reasoningEffort`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs:39-211`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs:1-215` (pass `reasoning_effort` override into `ThreadMeta` creation)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Consumes: `crate::rpc::thread::settings::effort` validation / `yi_agent_runtime::models::supported_efforts` (or existing helper in `rpc/thread/settings/effort.rs`), `crate::thread_store::ThreadMode`, `with_session_reasoning_effort`.
- Produces: `thread/start` RPC accepting optional `permissionMode` / `permission_mode` (`"normal" | "yolo"`) and `reasoningEffort` / `reasoning_effort` (`string | null`), returning effective `permission_mode` and `reasoning_effort` and persisting them to `ThreadMeta`.

- [ ] **Step 1: Write failing Rust tests for `thread/start` with `permissionMode` and `reasoningEffort`**

Add tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`:

```rust
#[tokio::test]
async fn thread_start_applies_permission_mode_and_reasoning_effort() {
    let mut h = TestHarness::with_models(/* catalog with model supporting low/high */).await;
    let res = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({
            "permissionMode": "yolo",
            "reasoningEffort": "high",
        }),
    )
    .await;
    assert_eq!(res["result"]["permission_mode"], "yolo");
    assert_eq!(res["result"]["reasoning_effort"], "high");

    // Resume verifies both values were persisted to ThreadMeta.
    let tid = res["result"]["thread_id"].as_str().unwrap().to_string();
    let resumed = rpc(&mut h, 3, "thread/resume", serde_json::json!({ "threadId": tid })).await;
    assert_eq!(resumed["result"]["permission_mode"], "yolo");
    assert_eq!(resumed["result"]["reasoning_effort"], "high");
}

#[tokio::test]
async fn thread_start_rejects_invalid_permission_mode() {
    let mut h = TestHarness::new().await;
    let res = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "permissionMode": "admin" }),
    )
    .await;
    assert_eq!(res["error"]["code"], -32602);
}

#[tokio::test]
async fn thread_start_falls_back_when_reasoning_effort_unsupported() {
    let mut h = TestHarness::with_models(/* model whose supported_efforts excludes "xhigh" */).await;
    let res = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "reasoningEffort": "xhigh" }),
    )
    .await;
    assert!(res["error"].is_null());
    assert_ne!(res["result"]["reasoning_effort"], "xhigh");
}
```

*(Adapt `TestHarness` setup to match existing helper constructors in `model_settings.rs`.)*

- [ ] **Step 2: Run the new tests to verify they fail**

Run (from `yi-agent-rs/`):
`cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_start_applies_permission_mode_and_reasoning_effort) | test(thread_start_rejects_invalid_permission_mode) | test(thread_start_falls_back_when_reasoning_effort_unsupported)'`
Expected: FAIL (`permission_mode` is still `"normal"`, invalid mode is ignored, `reasoning_effort` is not applied).

- [ ] **Step 3: Implement `permissionMode` and `reasoningEffort` parsing, validation, fallback, and persistence**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`:
   - Parse `permissionMode` (fallback `permission_mode`):
     - Missing or `null` -> `ThreadMode::Normal`.
     - `"normal"` -> `ThreadMode::Normal`, `"yolo"` -> `ThreadMode::Yolo`.
     - Any other value -> `state.err(id, RpcError::invalid_params("mode must be \"normal\" or \"yolo\"")).await?; return Ok(Flow::Continue);`.
   - Parse `reasoningEffort` (fallback `reasoning_effort`):
     - Missing or `null` -> `None`.
     - Non-string -> `state.err(id, RpcError::invalid_params("effort must be a string or null")).await?; return Ok(Flow::Continue);`.
     - String: check against the 7-tier whitelist (`none|minimal|low|medium|high|xhigh|max`) AND target model's `supported_efforts` (using the same catalog resolution as `rpc/thread/settings/effort.rs`). If not in whitelist or unsupported by the resolved model, fall back to `None` (do not fail `thread/start`).
   - Pass `reasoning_effort_override.clone()` into `with_session_reasoning_effort(reasoning_effort_override.clone(), || ...)` and into `start_thread_core(..., reasoning_effort_override, ...)`.
2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`:
   - Accept `reasoning_effort_override: Option<String>` in `start_thread_core` (update all existing call sites to pass `None` where no override applies) and set `reasoning_effort: reasoning_effort_override` on `ThreadMeta` instead of hardcoded `None`.

- [ ] **Step 4: Run tests and verify they pass**

Run (from `yi-agent-rs/`):
`cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_start_)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs
git commit -m "feat(app-server): accept permissionMode and reasoningEffort in thread/start"
```

---

### Task 2: Per-Slot New-Thread Defaults Storage & `threadStartParams` Extension

**Files:**
- Create: `desktop/src/lib/newThreadDefaults.ts`
- Create: `desktop/src/lib/newThreadDefaults.test.ts`
- Modify: `desktop/src/lib/threadStart.ts:1-27`
- Modify: `desktop/src/lib/threadStart.test.ts`

**Interfaces:**
- Consumes: `ThreadMode` from `./types`, `Slot` from `./slots`.
- Produces:
  - `NewThreadDefaults`: `{ cwd?: string | null; mode?: ThreadMode; modelRef?: string | null; reasoningEffort?: string | null }`
  - `readNewThreadDefaults(slot: Slot, storage?: StorageLike): NewThreadDefaults`
  - `patchNewThreadDefaults(slot: Slot, patch: Partial<NewThreadDefaults>, storage?: StorageLike): NewThreadDefaults`
  - `resolveDraftCwd(opts: { preferredCwd?: string | null; currentThreadCwd?: string | null; rememberedCwd?: string | null; workspaces: Workspace[] }): string | null`
  - `threadStartParams(opts?: string | ThreadStartOptions): Record<string, string>` (backward-compatible with string `cwd` AND accepts `{ cwd?, permissionMode?, modelRef?, reasoningEffort? }`).

- [ ] **Step 1: Write failing unit tests for `newThreadDefaults.ts` and `threadStart.ts`**

Create `desktop/src/lib/newThreadDefaults.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  patchNewThreadDefaults,
  readNewThreadDefaults,
  resolveDraftCwd,
} from "./newThreadDefaults";

function memoryStorage() {
  const m = new Map<string, string>();
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => { m.set(k, v); },
    removeItem: (k: string) => { m.delete(k); },
  };
}

describe("newThreadDefaults", () => {
  it("isolates defaults per slot and validates mode", () => {
    const s = memoryStorage();
    patchNewThreadDefaults("local", { mode: "yolo", modelRef: "claude", reasoningEffort: "high", cwd: "/a" }, s);
    patchNewThreadDefaults("remote:srv1", { mode: "normal", modelRef: "gpt", cwd: "/srv/b" }, s);

    expect(readNewThreadDefaults("local", s)).toEqual({
      mode: "yolo",
      modelRef: "claude",
      reasoningEffort: "high",
      cwd: "/a",
    });
    expect(readNewThreadDefaults("remote:srv1", s)).toEqual({
      mode: "normal",
      modelRef: "gpt",
      cwd: "/srv/b",
    });
  });

  it("ignores malformed JSON and invalid mode values", () => {
    const s = memoryStorage();
    s.setItem("yi-agent.newThreadDefaults:local", "{bad");
    expect(readNewThreadDefaults("local", s)).toEqual({});
    s.setItem("yi-agent.newThreadDefaults:local", JSON.stringify({ mode: "bogus", modelRef: 123 }));
    expect(readNewThreadDefaults("local", s)).toEqual({});
  });

  it("resolves draft cwd in priority order: preferred -> current -> remembered -> first existing", () => {
    const workspaces = [
      { path: "/missing", exists: false },
      { path: "/w1", exists: true },
      { path: "/w2", exists: true },
    ];
    expect(resolveDraftCwd({ preferredCwd: "/w2", currentThreadCwd: "/w1", workspaces })).toBe("/w2");
    expect(resolveDraftCwd({ currentThreadCwd: "/w2", rememberedCwd: "/w1", workspaces })).toBe("/w2");
    expect(resolveDraftCwd({ currentThreadCwd: "/missing", rememberedCwd: "/w1", workspaces })).toBe("/w1");
    expect(resolveDraftCwd({ workspaces })).toBe("/w1");
    expect(resolveDraftCwd({ workspaces: [{ path: "/missing", exists: false }] })).toBeNull();
  });
});
```

Add cases to `desktop/src/lib/threadStart.test.ts` verifying `threadStartParams({ cwd: "/p", permissionMode: "yolo", modelRef: "sonnet", reasoningEffort: "high" })` emits `{ cwd: "/p", permissionMode: "yolo", modelRef: "sonnet", reasoningEffort: "high" }` and omits `null`/`undefined` fields.

- [ ] **Step 2: Run tests to verify they fail**

Run (from `desktop/`):
`npx vitest run src/lib/newThreadDefaults.test.ts src/lib/threadStart.test.ts`
Expected: FAIL (module not found / signature mismatch).

- [ ] **Step 3: Implement `newThreadDefaults.ts` and extend `threadStart.ts`**

1. Implement `desktop/src/lib/newThreadDefaults.ts`:
   - Key format: `` `yi-agent.newThreadDefaults:${slot}` ``.
   - Wrap storage reads/writes in `try/catch`; default `storage = globalThis.localStorage`.
   - Validate `mode` (`"normal" | "yolo"`), `cwd` (`string | null`), `modelRef` (`string | null`), `reasoningEffort` (`string | null`).
   - Implement `resolveDraftCwd` checking `preferredCwd` (if provided, allow directly even if not yet in `workspaces`, or if in `workspaces` ensure `exists !== false`), then `currentThreadCwd` (must exist in `workspaces` with `exists`), then `rememberedCwd` (must exist in `workspaces` with `exists`), then first `w` in `workspaces` with `w.exists`, else `null`.
2. Update `desktop/src/lib/threadStart.ts`:
   - Export `interface ThreadStartOptions { cwd?: string; permissionMode?: ThreadMode; modelRef?: string | null; reasoningEffort?: string | null }`.
   - Keep `threadStartParams(input?: string | ThreadStartOptions)` compatible with existing string callers and include `permissionMode`, `modelRef`, `reasoningEffort` when non-null/defined.

- [ ] **Step 4: Run tests to verify they pass**

Run (from `desktop/`):
`npx vitest run src/lib/newThreadDefaults.test.ts src/lib/threadStart.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/newThreadDefaults.ts desktop/src/lib/newThreadDefaults.test.ts \
        desktop/src/lib/threadStart.ts desktop/src/lib/threadStart.test.ts
git commit -m "feat(desktop): add per-slot new-thread defaults storage and threadStartParams options"
```

---

### Task 3: Rounded-Rectangle `WorkspaceBubble` Component & i18n Strings

**Files:**
- Create: `desktop/src/components/WorkspaceBubble.tsx`
- Create: `desktop/src/components/WorkspaceBubble.test.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts` (add `home.workspace.*` keys)
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts` (add matching English keys)

**Interfaces:**
- Consumes: `Workspace` from `../lib/types`, `Popover` from `../ui/Popover`, `basename` from `../lib/path` (or existing path helper), `useI18n` from `../lib/i18n`.
- Produces:
  ```ts
  export function WorkspaceBubble(props: {
    cwd: string | null;
    workspaces: Workspace[];
    onSelect: (path: string) => void;
    onBrowse: () => void;
    disabled?: boolean;
  }): JSX.Element
  ```

- [ ] **Step 1: Write failing tests for `WorkspaceBubble`**

Create `desktop/src/components/WorkspaceBubble.test.tsx` covering:
1. Renders a rounded-rectangle trigger button (`rounded-lg`, NOT `rounded-full`) showing `basename(cwd)` and full path in `title`.
2. When `cwd === null`, displays the "选择工作区…" placeholder text and dashed border styling.
3. Clicking the trigger opens a menu listing all workspaces with name + abbreviated path, marks current `cwd` with a checkmark (`aria-checked="true"` or `data-selected="true"`), disables `exists: false` rows, calls `onSelect(path)` and closes menu on click.
4. Clicking "浏览其他文件夹…" calls `onBrowse()` and closes menu.

- [ ] **Step 2: Run test to verify it fails**

Run (from `desktop/`):
`npx vitest run src/components/WorkspaceBubble.test.tsx`
Expected: FAIL (component does not exist).

- [ ] **Step 3: Add i18n keys and implement `WorkspaceBubble.tsx`**

1. Add keys to `zh/shell.ts` and `en/shell.ts`:
   - `home.workspace.pick`: `"选择工作区…"` / `"Choose workspace…"`
   - `home.workspace.aria`: `"选择工作区"` / `"Select workspace"`
   - `home.workspace.browse`: `"浏览其他文件夹…"` / `"Browse another folder…"`
2. Implement `desktop/src/components/WorkspaceBubble.tsx`:
   - Outer wrapper: `relative inline-flex` with `data-testid="workspace-bubble"`.
   - Trigger button: `inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium` (rounded rectangle, NOT pill).
     - Selected state: `border border-line/80 bg-raised/70 text-fg shadow-xs transition-colors hover:border-line-strong hover:bg-raised`.
     - Empty state (`cwd === null`): `border border-dashed border-accent-soft-border bg-accent-soft/60 text-fg hover:bg-accent-soft`.
     - Contains 13px folder SVG icon, truncated `basename(cwd)` (`max-w-[240px] truncate`), and 12px chevron that rotates `rotate-180` when open.
   - Dropdown (`Popover`): `min-w-[240px] max-w-[340px] rounded-xl border border-line-strong bg-raised p-1 shadow-xl`, lists workspaces (directory name + muted path + checkmark for active + disabled for `!w.exists`), divider, and browse button.

- [ ] **Step 4: Run tests to verify they pass**

Run (from `desktop/`):
`npx vitest run src/components/WorkspaceBubble.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/WorkspaceBubble.tsx desktop/src/components/WorkspaceBubble.test.tsx \
        desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add rounded-rectangle WorkspaceBubble component"
```

---

### Task 4: Draft-Mode Support in `ModelPicker`

**Files:**
- Modify: `desktop/src/components/ModelPicker.tsx:52-363`
- Modify: `desktop/src/components/ModelPicker.test.tsx`

**Interfaces:**
- Consumes: `listModels`, `buildModelOptions`, `buildEffortOptions`, `entrySupportedEfforts`.
- Produces: Optional `draftMode?: boolean` prop on `ModelPicker` (and `onDraftModelChange?: (ref: string | null, model: string | null) => void`, `onDraftEffortChange?: (effort: string | null) => void`). When `draftMode` is true and `threadId === null`, triggers stay enabled, `model/list` still loads, selecting a model or effort invokes the draft callbacks directly without calling `thread/setModel` or `thread/setReasoningEffort`, and invalid/deleted remembered `currentRef` or unsupported `currentEffort` visually degrades to default.

- [ ] **Step 1: Write failing tests in `ModelPicker.test.tsx` for `draftMode`**

Add tests verifying:
1. With `draftMode={true}` and `threadId={null}`, model trigger and effort trigger are NOT disabled, `model/list` is fetched.
2. Picking a model in `draftMode` calls `onDraftModelChange(ref, resolvedModel)` and NEVER calls `thread/setModel`.
3. Picking an effort in `draftMode` calls `onDraftEffortChange(effort)` and NEVER calls `thread/setReasoningEffort`.
4. When `currentRef` is not found in loaded `catalog.models`, trigger degrades gracefully to displaying the global default model label.

- [ ] **Step 2: Run tests to verify they fail**

Run (from `desktop/`):
`npx vitest run src/components/ModelPicker.test.tsx`
Expected: FAIL on new draftMode cases.

- [ ] **Step 3: Implement `draftMode` support in `ModelPicker.tsx`**

- Compute `const interactive = draftMode || threadId !== null;`.
- Gate disabled states on `!interactive || busy` instead of `threadId === null || busy`.
- In `pickModel`: when `draftMode && threadId === null`, resolve the selected entry's `model` from `catalog`, call `onDraftModelChange?.(nextRef, resolvedModel)`, close menu, and return without RPC.
- In `pickEffort`: when `draftMode && threadId === null`, call `onDraftEffortChange?.(nextEffort)`, close menu, and return without RPC.
- When `draftMode` is true and `currentRef !== null` is absent from `catalog.models` (after catalog loads), treat effective ref as `null` for display and effort option calculation.

- [ ] **Step 4: Run tests to verify they pass**

Run (from `desktop/`):
`npx vitest run src/components/ModelPicker.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ModelPicker.tsx desktop/src/components/ModelPicker.test.tsx
git commit -m "feat(desktop): support draft mode in ModelPicker without thread RPC"
```

---

### Task 5: Wire Draft State Machine, Real-Time Config Memory & All Entry Points

**Files:**
- Modify: `desktop/src/hooks/useThreadMutations.ts`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/components/ThreadSidebar.tsx:870-879,2720-2780`
- Modify: `desktop/src/components/MainLayout.tsx:550-715,943-975`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `readNewThreadDefaults`, `patchNewThreadDefaults`, `resolveDraftCwd`, `threadStartParams`, `WorkspaceBubble`, `ModelPicker` (`draftMode`).
- Produces:
  - `DraftThread` state in `App.tsx` (`const DRAFT_ATTACHMENT_KEY = "__draft__"`).
  - `enterDraftThread(preferredCwd?: string)` entering draft state with resolved `cwd` + remembered `mode`, `modelRef`, `reasoningEffort`.
  - Real-time `patchNewThreadDefaults(activeSlotRef.current, ...)` on every mode / model / effort change (both draft and existing threads) and workspace change in draft mode.
  - Deferred creation inside `send` when `draftThread !== null`: picks directory if `cwd === null`, calls `newThread({ cwd, permissionMode, modelRef, reasoningEffort })`, moves `__draft__` attachments to the new `thread_id`, clears `draftThread`, and sends the message.

- [ ] **Step 1: Write failing integration tests in `ThreadSidebar.test.tsx` and `App.test.tsx`**

Update/add tests covering:
1. `ThreadSidebar`: clicking "+ 新建会话" calls `onNew()` directly (does NOT open workspace popover menu). Right-clicking a workspace header and clicking "新建会话" calls `onNew(g.workspace)`.
2. `App.test.tsx`:
   - Clicking "+ 新建会话" enters draft home ("开始构建你的想法"), renders `[data-testid="workspace-bubble"]` outside the composer card with the previous window's workspace, does NOT call `thread/start`.
   - Changing permission mode / model / reasoning effort in an existing thread persists them; subsequently clicking "+ 新建会话" initializes the draft with those exact values.
   - Changing workspace via `WorkspaceBubble` updates the draft cwd; submitting the first message calls `thread/start` with `{ cwd, permissionMode, modelRef, reasoningEffort }` and then `turn/start` with the user text.
   - Right-clicking a workspace folder -> "新建会话" enters draft mode with `WorkspaceBubble` pre-selected to that workspace.
   - Switching to an existing thread or opening kanban exits draft mode without leaving an empty thread in the sidebar.
   - Update existing `App.test.tsx` tests that previously expected clicking "+ 新建会话" to open a sidebar directory menu (e.g. lines 4565, 10428, 12389) so they reflect the new deferred-creation flow or use the workspace right-click / send flow as appropriate.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run (from `desktop/`):
`npx vitest run src/components/ThreadSidebar.test.tsx src/App.test.tsx`
Expected: FAIL on the new draft-state assertions.

- [ ] **Step 3: Implement the draft state machine and wiring**

1. `ThreadSidebar.tsx`:
   - Simplify `onNewThreadClick`: remove the `newMenuOpen` popover from the top "+ 新建会话" button; clicking calls `onNew()` directly (no `aria-haspopup="menu"`).
   - Keep workspace right-click menu "新建会话" calling `onNew(g.workspace)`.
   - Keep workspaces header `+` button calling `onBrowse()`.
2. `useThreadMutations.ts`:
   - Extend `newThread(input?: string | ThreadStartOptions)` to pass `threadStartParams(input)` to `thread/start`, record `permission_mode`, `model_ref`, `reasoning_effort` from response, and return `thread_id`.
   - Update `setThreadMode`, `changeThreadModel`, `changeThreadEffort` to call `patchNewThreadDefaults(activeSlotRef.current, ...)` on success.
   - Update `onBrowse` / `selectRemoteDir`: when browsing to add a workspace (not linking), call `workspace/add`, refresh workspaces, and invoke `onEnterDraft(path)` instead of immediately calling `newThread(path)`. When browsing was triggered from draft submit (`cwd === null`), return the picked path to the caller so submit can proceed.
3. `App.tsx` & `useComposerActions.ts`:
   - Add `draftThread: DraftThread | null` state and `enterDraftThread(preferredCwd?: string)`:
     - Captures `currentThreadCwd = current?.info?.cwd ?? null` before clearing selection.
     - Reads `defaults = readNewThreadDefaults(activeSlotRef.current)`.
     - Resolves `cwd = resolveDraftCwd({ preferredCwd, currentThreadCwd, rememberedCwd: defaults.cwd, workspaces: sess.workspaces })`.
     - Sets `draftThread = { cwd, mode: defaults.mode ?? "normal", modelRef: defaults.modelRef ?? null, reasoningEffort: defaults.reasoningEffort ?? null, text: "", links: [] }`.
     - Clears `sess.setCurrentId(null)`, `store.select(null)`, closes panel/trace/diff, exits kanban (`setKanbanProject(null)`).
   - Wire `onNew` (sidebar button, `Cmd+N`, workspace right-click) to `enterDraftThread(cwd)`.
   - Clear `draftThread` and `__draft__` attachments on `selectThread`, `switchSlot`, and opening kanban.
   - In `useComposerActions.ts`:
     - Allow `addPendingAttachments` / `pickAttachments` / `removePendingAttachment` to target `DRAFT_ATTACHMENT_KEY` when `draftThread !== null`.
     - In `send`: when `draftThread !== null`, ensure `cwd` (prompt directory picker if `null`), validate `modelRef`/`reasoningEffort`, persist `patchNewThreadDefaults`, call `newThread({ cwd, permissionMode: draftThread.mode, modelRef: draftThread.modelRef, reasoningEffort: draftThread.reasoningEffort })`, migrate `__draft__` attachments to the returned `thread_id`, clear `draftThread`, and proceed with sending the turn. If `newThread` fails, keep `draftThread` intact and show the error.
4. `MainLayout.tsx`:
   - When `isHomeEmpty && draftThread !== null`, render `<WorkspaceBubble ... />` immediately above `<MessageInput variant="home" ... />` inside the same centered max-width wrapper (`w-full max-w-[720px]`), left-aligned with `mb-2`.
   - When `draftThread !== null`:
     - `MessageInput` `disabled={false}`, `value={draftThread.text}`, `draftLinks={draftThread.links}`, `mode={draftThread.mode}`, `onModeChange` updates draft + `patchNewThreadDefaults`.
     - `ModelPicker` renders with `draftMode={true}`, `threadId={null}`, `currentRef={draftThread.modelRef}`, `currentEffort={draftThread.reasoningEffort}`, and draft callbacks that update `draftThread` + `patchNewThreadDefaults`.
     - `attachments={pending[DRAFT_ATTACHMENT_KEY] ?? []}`.

- [ ] **Step 4: Run desktop tests and typecheck**

Run (from `desktop/`):
`npm run typecheck && npm test`
Expected: PASS (all tests green, zero TS errors).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useThreadMutations.ts desktop/src/hooks/useComposerActions.ts \
        desktop/src/components/ThreadSidebar.tsx desktop/src/components/MainLayout.tsx \
        desktop/src/App.tsx desktop/src/components/ThreadSidebar.test.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): implement deferred new-thread draft state and workspace bubble"
```

---

### Task 6: Visual Verification (`ui-screenshot`) & Full CI Verification

**Files:**
- Modify (if needed for fixture): `desktop/src/dev/` screenshot fixture for home draft state with `WorkspaceBubble`

**Interfaces:**
- Consumes: `ui-screenshot` skill (`cd desktop && npm run shot -- --page <fixture>`), `just ci` in `yi-agent-rs/`.
- Produces: Verified light & dark theme screenshots of the home draft screen with the rounded-rectangle workspace bubble aligned outside the top-left edge of the composer card, plus green CI across Rust and desktop.

- [ ] **Step 1: Add or update a screenshot fixture rendering HomeHero + WorkspaceBubble + home MessageInput**

Ensure the fixture renders both a selected-workspace state (e.g. `yi-agent`) and verifies layout at desktop viewport width (>= 900px).

- [ ] **Step 2: Capture and inspect light and dark screenshots**

Run (from `desktop/`):
```bash
npm run shot -- --page <fixture> --theme light --viewport 1100x760
npm run shot -- --page <fixture> --theme dark --viewport 1100x760
```
Inspect both PNGs via `view_image` to verify:
- Bubble is a crisp rounded rectangle (`rounded-lg`), NOT a full pill.
- Bubble sits cleanly outside the top-left edge of the composer card with ~8px gap (`mb-2`) and exact left alignment.
- Text, icon, border, and contrast look balanced in both light and dark themes.
Fix any visual polish issues found and re-capture.

- [ ] **Step 3: Run full Rust + desktop verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm run typecheck && npm test
```
Expected: All checks and tests PASS.

- [ ] **Step 4: Commit any fixture or polish changes**

```bash
git add -A
git commit -m "test(desktop): add visual fixture and polish for home workspace bubble"
```
