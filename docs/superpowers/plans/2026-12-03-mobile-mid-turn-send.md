# Mobile Mid-Turn Stop/Send Toggle Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On mobile/iOS during an active main-session turn, dynamically switch the composer's single primary action button from **Stop** to **Send** whenever the user has non-empty input (or pending attachments), sending mid-turn text via the existing `turn/interject` flow, and returning to **Stop** when the input is empty.

**Architecture:** All mobile/iOS UI runs the shared React bundle in `desktop/src/` gated by `isMobile`. Two focused files control this behavior: `desktop/src/lib/sideCommands.ts` (`sideInputPolicy`) decides whether mobile running input resolves to `"stop"` or `"sendMain"`, and `desktop/src/components/MessageInput.tsx` renders a single primary action button on mobile while keeping desktop's side-by-side Stop + Send and side-view's Stop-only behavior untouched. Backend `turn/interject` and `App.tsx`'s `send()` (including `-32012`/`-32013` mismatch retry) already work over relay and require no changes.

**Tech Stack:** TypeScript, React 18, Vitest, Testing Library (`@testing-library/react`), Vite (`desktop/`).

## Global Constraints

- Do NOT modify any Rust / backend code or protocol definitions (`turn/interject`, `turn/interrupt`, `turn/start` stay as-is).
- Do NOT change desktop (`!isMobile`) behavior: desktop running main turns keep Stop and Send side-by-side.
- Do NOT change side-session (`view === "side"`) running behavior: side sessions do not support interjection and stay Stop-only on both desktop and mobile.
- Do NOT change mobile keyboard behavior: soft-keyboard `Enter` stays newline-only (`!isMobile` guard remains).
- Whitespace-only input (`text.trim() === ""` with `attachmentCount === 0`) counts as empty and keeps **Stop** visible.
- Mobile toolbar right-side renders **at most one** primary action button at any time (`Stop` / `执行命令` / `Send`).
- Never include `Co-Authored-By: Claude ...` in commit messages; use conventional commits.

---

### Task 1: Update `sideInputPolicy` for mobile mid-turn input

**Files:**
- Modify: `desktop/src/lib/sideCommands.ts:40-44` (doc comment), `desktop/src/lib/sideCommands.ts:150-154` (`sideInputPolicy`), `desktop/src/lib/sideCommands.ts:198-200` (comment)
- Test: `desktop/src/lib/sideCommands.test.ts:98-123`

**Interfaces:**
- Consumes: `SideInputPolicyInput` (`desktop/src/lib/sideCommands.ts:21-33`)
- Produces: `sideInputPolicy(input: SideInputPolicyInput): SideInputDecision`
  - When `platform === "mobile" && view === "main" && running === true`:
    - `text.trim() === "" && attachmentCount === 0` -> `{ action: "stop" }`
    - non-empty text (not a side command) or `attachmentCount > 0` (not a command) -> `{ action: "sendMain" }`
    - exact side command (`/btw ...`, `/side ...`, `/back`, `/close`) -> `{ action: "executeSideCommand", command }` (or `"blocked"` if invalid / with attachments)
  - When `view === "side" && running === true`: unchanged `{ action: "stop" }`

- [ ] **Step 1: Update and add failing tests in `desktop/src/lib/sideCommands.test.ts`**

Replace lines 98–114 of `desktop/src/lib/sideCommands.test.ts` with:

```ts
  it("returns stop on a running mobile parent only when input is empty or whitespace", () => {
    const mobile = base({ platform: "mobile", view: "main", running: true });
    expect(sideInputPolicy({ ...mobile, text: "" })).toEqual({ action: "stop" });
    expect(sideInputPolicy({ ...mobile, text: "   \n\t  " })).toEqual({ action: "stop" });
  });

  it("allows mid-turn main send and exact side commands on mobile when input is non-empty", () => {
    const mobile = base({ platform: "mobile", view: "main", running: true });
    expect(sideInputPolicy({ ...mobile, text: "ordinary" })).toEqual({
      action: "sendMain",
    });
    expect(sideInputPolicy({ ...mobile, text: "", attachmentCount: 1 })).toEqual({
      action: "sendMain",
    });
    expect(sideInputPolicy({ ...mobile, text: "/sidebar" })).toEqual({
      action: "sendMain",
    });
    expect(sideInputPolicy({ ...mobile, text: "/help" })).toEqual({
      action: "sendMain",
    });
    expect(sideInputPolicy({ ...mobile, text: "/clear" })).toEqual({
      action: "sendMain",
    });
    expect(sideInputPolicy({ ...mobile, text: "/btw question" }).action).toBe(
      "executeSideCommand",
    );
    expect(sideInputPolicy({ ...mobile, text: "/side question" }).action).toBe(
      "executeSideCommand",
    );
  });
```

- [ ] **Step 2: Run the unit test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/sideCommands.test.ts`
Expected: FAIL on `allows mid-turn main send and exact side commands on mobile when input is non-empty` (expected `{ action: "sendMain" }`, received `{ action: "stop" }`).

- [ ] **Step 3: Implement the policy change in `desktop/src/lib/sideCommands.ts`**

Update `desktop/src/lib/sideCommands.ts:150-155`:

```ts
  if (input.platform === "mobile" && input.running) {
    // 手机主视图运行中：无有效输入（空或纯空格且无附件）时显示 Stop；
    // 有输入时允许走主会话发送（由上层按 turn/interject 投递）。
    if (input.text.trim() === "" && input.attachmentCount === 0) {
      return { action: "stop" };
    }
  }
  return { action: "sendMain" };
```

Also update the stale comments in `desktop/src/lib/sideCommands.ts` at line 41 (`- stop：旁支运行中拦截，或手机主视图运行中且无有效输入时显示 Stop。`) and lines 198–199 (`// 父会话跑着也能开旁支——这正是它存在的理由。`).

- [ ] **Step 4: Run the unit test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/sideCommands.test.ts`
Expected: PASS (all tests in `sideCommands.test.ts` green).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/lib/sideCommands.ts desktop/src/lib/sideCommands.test.ts
git commit -m "feat(mobile): allow mid-turn sendMain in sideInputPolicy when input is non-empty"
```

---

### Task 2: Single-button Stop/Send toggle and slash popup in `MessageInput`

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:512-516` (slash popup condition), `desktop/src/components/MessageInput.tsx:624-684` (action button rendering)
- Test: `desktop/src/components/MessageInput.test.tsx:381-391`, `desktop/src/components/MessageInput.test.tsx:976-1066`

**Interfaces:**
- Consumes: `sideInputPolicy` from `desktop/src/lib/sideCommands.ts` returning `{ action: "stop" | "sendMain" | "sendSide" | "executeSideCommand" | "blocked", ... }`
- Produces: `MessageInput` button rendering contract:
  - Desktop (`!isMobile`): unchanged (Stop when `turnActive`; Send when `!(isSideView && turnActive)`).
  - Mobile (`isMobile`): exactly one primary button:
    1. `isSideView && turnActive` -> `Stop` (`onClick={onInterrupt}`, `disabled={stopDisabled}`)
    2. `hasSideCommand` -> `执行命令` (`onClick={handleSendClick}`, `disabled={disabled || compacting}`)
    3. `turnActive && policy.action === "stop"` -> `Stop` (`onClick={onInterrupt}`, `disabled={stopDisabled}`)
    4. otherwise -> `Send` (`onClick={handleSendClick}`, `disabled={sendDisabled}`)
  - Slash popup `onChange` arming: `(!turnActive || !isSideView) && /^\/[^\s/]*$/.test(next.trim())`

- [ ] **Step 1: Update and add failing tests in `desktop/src/components/MessageInput.test.tsx`**

1) Replace lines 381–391 (`keeps mobile running turns Stop-only and Enter inert`) with:

```tsx
    it("shows Stop on mobile running turn when empty, switches to Send on input, and keeps Enter inert", () => {
      const onSend = vi.fn(async () => true);
      const onInterrupt = vi.fn();
      const { rerender } = renderInput({
        isMobile: true,
        turnActive: true,
        onSend,
        onInterrupt,
        value: "",
      });
      // 空输入：仅显示 Stop，不显示 Send
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: /^stop$/i }));
      expect(onInterrupt).toHaveBeenCalledTimes(1);

      // 纯空格：仍视为无输入，保持 Stop
      rerender(
        <MessageInput
          isMobile
          turnActive
          onSend={onSend}
          onInterrupt={onInterrupt}
          onSlashCommand={vi.fn(async () => true)}
          value="   "
          onDraftChange={vi.fn()}
        />,
      );
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();

      // 输入有效文本：Stop 隐藏，切换为 Send；Enter 仍只换行不发送
      rerender(
        <MessageInput
          isMobile
          turnActive
          onSend={onSend}
          onInterrupt={onInterrupt}
          onSlashCommand={vi.fn(async () => true)}
          value="draft"
          onDraftChange={vi.fn()}
        />,
      );
      expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
      expect(onSend).not.toHaveBeenCalled();
      expect(onInterrupt).toHaveBeenCalledTimes(1);
      fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
      expect(onSend).toHaveBeenCalledWith("draft");

      // 清空文本：Send 变回 Stop
      rerender(
        <MessageInput
          isMobile
          turnActive
          onSend={onSend}
          onInterrupt={onInterrupt}
          onSlashCommand={vi.fn(async () => true)}
          value=""
          onDraftChange={vi.fn()}
        />,
      );
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
    });

    it("offers slash completion mid-turn on mobile main session", () => {
      renderInput({ isMobile: true, turnActive: true, value: "" });
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "/" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();
    });
```

Note: check `renderInput` helper's required props in `desktop/src/components/MessageInput.test.tsx` (lines 1–80) before writing the `rerender` JSX so all required props of `MessageInput` are passed cleanly (or use a small stateful wrapper component in the test so `fireEvent.change` updates `value` naturally without repeating props).

2) In `describe("MessageInput mobile side commands")` (lines 979–1065):
- Update `keeps ordinary text stop-only on a running mobile parent` (lines 979–992) to verify that ordinary text on a running mobile parent switches the button from Stop to Send and calls `onSend("extra context")` on click, while Stop is hidden.
- Update `offers an exact /btw command on a running mobile parent` (lines 994–1016): change `expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy()` (line 1007) to `expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull()` so mobile strictly renders a single primary button (`执行命令` only, no simultaneous Stop).
- Update `does not let a lookalike command bypass the mobile stop` (lines 1049–1065): on mobile running parent, `/sidebar` is now a normal slash input (not a side command), so Enter stays inert (`onSend` and `onSlashCommand` not called) and no `"执行命令"` button is rendered; tapping Send dispatches `onSlashCommand("sidebar", null)`.
- Keep `keeps only Stop on a running mobile side` (lines 1035–1047) and add a test confirming that typing ordinary text on a running mobile side still shows Stop only (no Send).

- [ ] **Step 2: Run the component tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL on the updated mobile running turn assertions (Stop is still rendered alongside/instead of Send, and slash popup does not open on mobile mid-turn).

- [ ] **Step 3: Implement the changes in `desktop/src/components/MessageInput.tsx`**

1) Update `textarea` `onChange` (lines 512–516):

```tsx
              // Re-arm the popup whenever the text still looks like a command name.
              // Main-session turns allow mid-turn input on both desktop and mobile;
              // running side sessions remain Stop-only.
              setPopupOpen((!turnActive || !isSideView) && /^\/[^\s/]*$/.test(next.trim()));
```

2) Replace the action button block (lines 647–683) so desktop stays identical and mobile renders strictly one primary action button:

```tsx
              {isMobile ? (
                isSideView && turnActive ? (
                  <button
                    type="button"
                    onClick={onInterrupt}
                    disabled={stopDisabled}
                    className="rounded-md bg-red-600 px-4 py-2 text-sm font-medium text-white hover:bg-red-500 disabled:opacity-50 max-md:ml-auto"
                  >
                    Stop
                  </button>
                ) : hasSideCommand ? (
                  <button
                    type="button"
                    onClick={handleSendClick}
                    disabled={disabled || compacting}
                    className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50 max-md:ml-auto"
                  >
                    执行命令
                  </button>
                ) : turnActive && policy.action === "stop" ? (
                  <button
                    type="button"
                    onClick={onInterrupt}
                    disabled={stopDisabled}
                    className="rounded-md bg-red-600 px-4 py-2 text-sm font-medium text-white hover:bg-red-500 disabled:opacity-50 max-md:ml-auto"
                  >
                    Stop
                  </button>
                ) : (
                  <button
                    type="button"
                    onClick={handleSendClick}
                    disabled={sendDisabled}
                    className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50 max-md:ml-auto"
                  >
                    {compacting ? "压缩中…" : "Send"}
                  </button>
                )
              ) : (
                <>
                  {turnActive && (
                    <button
                      type="button"
                      onClick={onInterrupt}
                      disabled={stopDisabled}
                      className="rounded-md bg-red-600 px-4 py-2 text-sm font-medium text-white hover:bg-red-500 disabled:opacity-50 max-md:ml-auto"
                    >
                      Stop
                    </button>
                  )}
                  {!(isSideView && turnActive) && (
                    <button
                      type="button"
                      onClick={handleSendClick}
                      disabled={sendDisabled}
                      className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50 max-md:ml-auto"
                    >
                      {compacting ? "压缩中…" : "Send"}
                    </button>
                  )}
                </>
              )}
```

Also clean up the duplicated comment block above lines 624–646 to accurately describe the new single-button mobile rule (Stop when empty or side running; 执行命令 for exact side commands; Send otherwise) and desktop's unchanged side-by-side rule.

- [ ] **Step 4: Run the component tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: PASS (all tests in `MessageInput.test.tsx` green).

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(mobile): toggle Stop/Send single action button based on mid-turn input"
```

---

### Task 3: Full frontend verification

**Files:**
- Verify only (no new files expected unless an integration test in `desktop/src/App.test.tsx` asserts the old mobile Stop-only behavior)

- [ ] **Step 1: Run the full desktop test suite and typecheck/build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites pass (including `App.test.tsx`, `sideCommands.test.ts`, `MessageInput.test.tsx`) and `vite build` succeeds with 0 TypeScript/bundle errors.

- [ ] **Step 2: Fix any broken integration test if `App.test.tsx` asserted the old mobile Stop-only rule**

If any test in `desktop/src/App.test.tsx` fails because it expected mobile running turns to stay Stop-only with non-empty text, update that assertion to match the new spec (empty -> Stop, non-empty -> Send via `turn/interject`), re-run `cd desktop && npm test && npm run build`, and commit.

- [ ] **Step 3: Check git status and diff**

Run: `git status -sb && git diff --stat origin/main..HEAD`
Expected: Clean working tree, changes limited to `desktop/src/lib/sideCommands.ts`, `desktop/src/lib/sideCommands.test.ts`, `desktop/src/components/MessageInput.tsx`, `desktop/src/components/MessageInput.test.tsx` (and `desktop/src/App.test.tsx` only if needed).
