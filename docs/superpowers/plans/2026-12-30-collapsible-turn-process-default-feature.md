# Collapsible Turn Process Default Feature & Meta Separator Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Graduate `collapsible_turn_process` from a dev-only experimental flag to an always-on default feature in desktop main chat (both `dev` and `release` builds, with no settings toggle), and add a `·` separator between duration and tool-call count in `TurnProcessFold`.

**Architecture:** Remove `COLLAPSIBLE_TURN_PROCESS_FLAG` from `yi-agent-flags::registry` with an anti-re-registration guard; strip all flag state, `touchedRef`, and handshake `flags/list` plumbing from `desktop/src/hooks/handshakeRecovery.ts`, `desktop/src/App.tsx`, and `desktop/src/components/MainLayout.tsx` so main `<ChatView>` unconditionally passes `collapsibleTurnProcess` while `SideChatPanel` stays flat; add a conditional `data-turn-process-meta-sep` `·` separator span in `desktop/src/components/TurnProcessFold.tsx`.

**Tech Stack:** Rust (`yi-agent-flags`, `cargo nextest`, `just ci`), TypeScript / React (`desktop`, Vitest, `tsc --noEmit`, `ui-screenshot`).

## Global Constraints

- Depends on kanban card `2026-12-30-turn-process-fold-top-spacing-design-2026-12-30-turn-process-fold-top-spacing` already merged into `main` (which updates `TurnProcessFold.tsx` outer margin to `mt-6 mb-1` and `TurnProcessFold.test.tsx`). Do NOT revert `mt-6 mb-1`.
- Do NOT add any toggle in desktop Settings ("通用" / "特色功能") or `preferences.json`.
- Keep `ChatView`'s `collapsibleTurnProcess?: boolean` prop (default `false`) and flat rendering path intact so `SideChatPanel` remains flat.
- Do NOT modify other experimental flags (`lead_agent`, `remote_ssh`, `persistent_mode`, `auto_resume_on_restart`) or `yi-agent-flags` build-kind hard gating.
- Preserve `TurnProcessFold`'s DOM contract: never output `data-item-id`, `data-item-index`, or `data-transcript-region`; keep `[data-turn-process-steps]` textContent pure (only the tool-call count string).
- Follow conventional commits without `Co-Authored-By: Claude ...`; run `cargo fmt --all` and `just ci-fast` before Rust commits, and `just ci` before finishing.

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` — remove `COLLAPSIBLE_TURN_PROCESS_FLAG` and its `REGISTRY` entry; add `"collapsible_turn_process"` to `graduated_flags_are_not_re_registered`.
- Modify: `desktop/src/components/TurnProcessFold.tsx` — render `<span aria-hidden="true" data-turn-process-meta-sep="" className="shrink-0 text-fg-faint">·</span>` before `[data-turn-process-steps]` when `showStepsMeta` is true; clean up experimental comment.
- Modify: `desktop/src/components/TurnProcessFold.test.tsx` — add assertions for `[data-turn-process-meta-sep]` presence (active & completed with tool calls) and absence (0 tool calls or steps-only fallback).
- Modify: `desktop/src/hooks/handshakeRecovery.ts` — remove `setCollapsibleTurnProcessEnabled`, `collapsibleTurnProcessTouchedRef`, and local `flags/list` extra RPC for `collapsible_turn_process`.
- Modify: `desktop/src/hooks/handshakeRecovery.test.ts` — remove `collapsible_turn_process` flag-reading tests; update remote-slot `flags/list` test to assert only the active slot is queried.
- Modify: `desktop/src/App.tsx` — remove `collapsibleTurnProcessEnabled` state, `collapsibleTurnProcessTouchedRef`, `flagsCall` write-back, and prop forwarding.
- Modify: `desktop/src/components/MainLayout.tsx` — remove `collapsibleTurnProcessEnabled` prop and pass `collapsibleTurnProcess` unconditionally to the main `<ChatView>`.
- Modify: `desktop/src/components/ChatView.tsx`, `desktop/src/lib/turnProcessGroup.ts`, `desktop/src/lib/i18n/messages/zh/shell.ts`, `desktop/src/lib/i18n/messages/en/shell.ts` — remove obsolete experimental-flag comments.
- Modify: `desktop/src/App.test.tsx` — remove `collapsible_turn_process` mock flag; replace experimental-toggle tests with default-on folding tests; adapt any existing tests affected by default folding of completed turns.
- Modify: `docs/project-management/yi-agent-flags.md`, `docs/project-management/desktop.md`, `docs/project-management/README.md` — record graduation and separator polish with verification criteria and updated counts.

---

### Task 1: Graduate `collapsible_turn_process` out of `yi-agent-flags` Registry

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Removes: `yi_agent_flags::registry::COLLAPSIBLE_TURN_PROCESS_FLAG` and its `REGISTRY` entry.
- Guarantees: `yi_agent_flags::find("collapsible_turn_process").is_none()`.

- [ ] **Step 1: Add `"collapsible_turn_process"` to `graduated_flags_are_not_re_registered` first (TDD red)**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, inside `tests::graduated_flags_are_not_re_registered`, expand the `graduated` array from `7` to `8` entries by prepending:

```rust
        let graduated: [(&str, &str); 8] = [
            (
                "collapsible_turn_process",
                "graduated on 2026-12-30 to a default feature (always on in desktop main chat in release and dev)",
            ),
            (
                "session_messaging",
                "graduated on 2026-12-29 to a default feature (always on in release and dev)",
            ),
            // ... keep the other 6 existing entries unchanged
        ];
```

- [ ] **Step 2: Run the test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-flags -E 'test(graduated_flags_are_not_re_registered)'
```
Expected: FAIL with `flag 'collapsible_turn_process' must not be re-registered`.

- [ ] **Step 3: Remove `COLLAPSIBLE_TURN_PROCESS_FLAG` and its `REGISTRY` entry**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`:
1. Delete:
   ```rust
   /// 对话流中将每轮 Agent 执行过程收进可折叠区域并展示耗时的实验开关。dev-only，默认关闭。
   pub const COLLAPSIBLE_TURN_PROCESS_FLAG: &str = "collapsible_turn_process";
   ```
2. Delete its `FlagDef` entry from `REGISTRY`:
   ```rust
       FlagDef {
           name: COLLAPSIBLE_TURN_PROCESS_FLAG,
           summary: "折叠执行过程：执行中展开完整过程，完成后自动折叠并展示本轮开发耗时，仅保留用户输入与最终报告",
           owner: "yichen",
           expires_on: "2027-06-30",
           default: false,
       },
   ```
3. In `tests::registered_flags_carry_complete_metadata`, remove `("collapsible_turn_process", COLLAPSIBLE_TURN_PROCESS_FLAG),` from `expected`.

- [ ] **Step 4: Run `yi-agent-flags` tests and formatting check**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && cargo nextest run --all-features -p yi-agent-flags
```
Expected: All tests in `yi-agent-flags` PASS.

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate collapsible_turn_process out of experimental registry"
```

---

### Task 2: Add `·` Separator Between Duration and Tool-Call Count in `TurnProcessFold`

**Files:**
- Modify: `desktop/src/components/TurnProcessFold.tsx`
- Test: `desktop/src/components/TurnProcessFold.test.tsx`

**Interfaces:**
- Produces DOM attribute `[data-turn-process-meta-sep]` containing `"·"` with `aria-hidden="true"` immediately before `[data-turn-process-steps]` whenever `showStepsMeta === true`.
- Preserves `[data-turn-process-steps]` textContent (`"N 次工具调用"` / `"N tool calls"`) and outer margin `mt-6 mb-1` from the predecessor card.

- [ ] **Step 1: Add failing tests in `desktop/src/components/TurnProcessFold.test.tsx`**

In `desktop/src/components/TurnProcessFold.test.tsx`:
1. In the completed-with-duration test (where `toolCallCount` is `3`), add:
   ```tsx
   expect(
     container.querySelector("[data-turn-process-meta-sep]")?.textContent,
   ).toBe("·");
   expect(
     container
       .querySelector("[data-turn-process-meta-sep]")
       ?.getAttribute("aria-hidden"),
   ).toBe("true");
   ```
2. In the steps-only fallback test (where `timing={null}`), add:
   ```tsx
   expect(container.querySelector("[data-turn-process-meta-sep]")).toBeNull();
   ```
3. Add a dedicated test covering active-with-tools, active-without-tools, and completed-without-tools:
   ```tsx
   it("renders a · separator between title and tool-call count only when tool-call meta is shown", () => {
     const { container, rerender } = render(
       <TurnProcessFold
         groupKey="g-sep"
         isActive
         expanded
         onToggle={() => {}}
         timing={{ turnId: "t1", startedAt: Date.now() - 5_000 }}
         stepCount={2}
         toolCallCount={3}
       >
         <div>body</div>
       </TurnProcessFold>,
     );
     expect(
       container.querySelector("[data-turn-process-meta-sep]")?.textContent,
     ).toBe("·");
     expect(
       container.querySelector("[data-turn-process-steps]")?.textContent,
     ).toBe("3 次工具调用");

     rerender(
       <TurnProcessFold
         groupKey="g-sep"
         isActive={false}
         expanded={false}
         onToggle={() => {}}
         timing={{ turnId: "t1", startedAt: 0, durationMs: 171_000 }}
         stepCount={1}
         toolCallCount={0}
       >
         <div>body</div>
       </TurnProcessFold>,
     );
     expect(container.querySelector("[data-turn-process-meta-sep]")).toBeNull();
     expect(container.querySelector("[data-turn-process-steps]")).toBeNull();
   });
   ```

- [ ] **Step 2: Run the test to verify it fails**

Run (in `desktop/`):
```bash
npx vitest run src/components/TurnProcessFold.test.tsx
```
Expected: FAIL because `[data-turn-process-meta-sep]` does not exist yet.

- [ ] **Step 3: Implement the `·` separator and clean up experimental comment in `desktop/src/components/TurnProcessFold.tsx`**

In `desktop/src/components/TurnProcessFold.tsx`:
1. Update the top JSDoc line from:
   `一整个回合的「可折叠执行过程」容器（experimental \`collapsible_turn_process\`）。`
   to:
   `一整个回合的「可折叠执行过程」容器。`
2. Replace the `{showStepsMeta && (...)}` block with:
   ```tsx
        {showStepsMeta && (
          <>
            <span
              aria-hidden="true"
              data-turn-process-meta-sep=""
              className="shrink-0 text-fg-faint"
            >
              ·
            </span>
            <span
              data-turn-process-steps=""
              className="shrink-0 text-base text-fg-faint transition-colors group-hover:text-fg"
            >
              {stepsMeta}
            </span>
          </>
        )}
   ```
   (Keep the outer container's `mt-6 mb-1 self-start` from the predecessor card untouched.)

- [ ] **Step 4: Run `TurnProcessFold` tests to verify green**

Run (in `desktop/`):
```bash
npx vitest run src/components/TurnProcessFold.test.tsx
```
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/components/TurnProcessFold.tsx desktop/src/components/TurnProcessFold.test.tsx
git commit -m "feat(desktop): add middle-dot separator before tool-call count in TurnProcessFold"
```

---

### Task 3: Remove `collapsible_turn_process` Flag Plumbing from `handshakeRecovery`

**Files:**
- Modify: `desktop/src/hooks/handshakeRecovery.ts`
- Modify: `desktop/src/hooks/handshakeRecovery.test.ts`

**Interfaces:**
- Removes from `HandshakeDeps` in `desktop/src/hooks/handshakeRecovery.ts`:
  - `setCollapsibleTurnProcessEnabled: (v: boolean) => void;`
  - `collapsibleTurnProcessTouchedRef: React.MutableRefObject<boolean>;`
- Guarantees: `flags/list` is sent once to the active `client` only (never an extra `flags/list` to `globalReader` when active slot is remote).

- [ ] **Step 1: Update `desktop/src/hooks/handshakeRecovery.test.ts` first**

In `desktop/src/hooks/handshakeRecovery.test.ts`:
1. Remove `collapsibleTurnProcessTouched?: boolean;` from harness options, remove `setCollapsibleTurnProcessEnabled` and `collapsibleTurnProcessTouchedRef` from the deps object passed to `createHandshakeRecovery`.
2. Update the remote-slot test (`flags/list 问当前槽位而不是本地全局读取器...`):
   - `local.request` should reject any `flags/list` call (or assert `seen.local === 0`), because `collapsible_turn_process` is no longer read from `flags/list`.
   - Assert `seen.active === 1`, `seen.local === 0`, `events` contains `"lead:true"`, and no `collapsibleTurnProcess:*` event is emitted.
3. Delete the dedicated `collapsible_turn_process` flag-reading tests (local reuse, fail-closed missing/stringly, remote slot local-read, `-32601` fail-closed, touchedRef protection).

- [ ] **Step 2: Run `handshakeRecovery.test.ts` to verify failure before implementation**

Run (in `desktop/`):
```bash
npx vitest run src/hooks/handshakeRecovery.test.ts
```
Expected: FAIL (remote-slot test sees `seen.local === 1` or TypeScript/runtime mismatch on missing `setCollapsibleTurnProcessEnabled`).

- [ ] **Step 3: Remove `collapsible_turn_process` logic from `desktop/src/hooks/handshakeRecovery.ts`**

In `desktop/src/hooks/handshakeRecovery.ts`:
1. Remove `setCollapsibleTurnProcessEnabled` and `collapsibleTurnProcessTouchedRef` from `HandshakeDeps` and from the destructured parameter list.
2. Replace the `localIsActive` / `localFlagsP` / `flagsP` block (lines ~467–530) with:
   ```ts
      // 灵动岛、推理速度可视化、实时演播台、看板与可折叠执行过程**都不在这里**读：
      // - 灵动岛、推理速度可视化与实时演播台已从实验开关毕业成
      //   `preferences.json` 里的普通偏好，随下面 `ui/settings/read` 一起回来。
      // - 看板与可折叠执行过程（`collapsible_turn_process`）已转正为默认功能，
      //   不再经 `flags/list` 门控：入口/能力对 release 与 dev 一律生效，老宿主
      //   磁盘上即便还留着旧键也不消费。
      let leadOn = false;
      const flagsP = timed("flags/list", async () => {
        try {
          const flags = await client.request<{
            flags?: Array<{ name?: unknown; enabled?: unknown }>;
          }>("flags/list", {});
          if (isStale()) return;
          const rows = flags.flags ?? [];
          const read = (name: string) =>
            rows.find((f) => f.name === name)?.enabled === true;
          leadOn = read("lead_agent");
          setLeadAgentEnabled(leadOn);
          setPersistentModeFlagEnabled(read("persistent_mode"));
        } catch {
          if (isStale()) return;
          // fail-closed：读不到就当关，与 Rust 侧同一口径。
          leadOn = false;
          setLeadAgentEnabled(false);
          setPersistentModeFlagEnabled(false);
        }
      });
   ```

- [ ] **Step 4: Run `handshakeRecovery.test.ts` to verify green**

Run (in `desktop/`):
```bash
npx vitest run src/hooks/handshakeRecovery.test.ts
```
Expected: All tests in `handshakeRecovery.test.ts` PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add desktop/src/hooks/handshakeRecovery.ts desktop/src/hooks/handshakeRecovery.test.ts
git commit -m "refactor(desktop): stop reading graduated collapsible_turn_process in handshake"
```

---

### Task 4: Enable `collapsibleTurnProcess` Unconditionally in Main Chat & Clean Up `App` / `MainLayout` / Comments

**Files:**
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/components/ChatView.tsx`
- Modify: `desktop/src/lib/turnProcessGroup.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: updated `HandshakeDeps` without `setCollapsibleTurnProcessEnabled` / `collapsibleTurnProcessTouchedRef` (from Task 3).
- Removes: `MainLayoutProps.collapsibleTurnProcessEnabled`.
- Guarantees: Main `<ChatView>` in `MainLayout.tsx` always receives `collapsibleTurnProcess` (`true`); `SideChatPanel.tsx` continues to omit `collapsibleTurnProcess` (`false`).

- [ ] **Step 1: Update `desktop/src/App.tsx` and `desktop/src/components/MainLayout.tsx`**

1. In `desktop/src/App.tsx`:
   - Delete `const [collapsibleTurnProcessEnabled, setCollapsibleTurnProcessEnabled] = useState<boolean>(false);` and its comment.
   - Delete `const collapsibleTurnProcessTouchedRef = useRef(false);` and its comment.
   - In `flagsCall`, remove:
     ```ts
     collapsibleTurnProcessTouchedRef.current = true;
     setCollapsibleTurnProcessEnabled(read("collapsible_turn_process"));
     ```
     and replace the comment above it with:
     `// 可折叠执行过程已转正为默认功能，主对话流恒开，不再经 flags/list 回灌。`
   - Remove `setCollapsibleTurnProcessEnabled` and `collapsibleTurnProcessTouchedRef` from the `createHandshakeRecovery(...)` call.
   - Remove `collapsibleTurnProcessEnabled` from the `<MainLayout ... />` props.
2. In `desktop/src/components/MainLayout.tsx`:
   - Remove `collapsibleTurnProcessEnabled: boolean;` from `MainLayoutProps` and its destructured parameters.
   - On the main `<ChatView>`, change:
     ```tsx
     // 实验 flag `collapsible_turn_process`（默认关）：只对**主**
     // 对话流生效，旁支 ChatView 刻意不传（保持平铺）。开关在
     // 设置「实验功能」里拨动后立即热切换。
     collapsibleTurnProcess={collapsibleTurnProcessEnabled}
     ```
     to:
     ```tsx
     // 主对话流默认开启可折叠执行过程；旁支 SideChatPanel 刻意不传（保持平铺）。
     collapsibleTurnProcess
     ```

- [ ] **Step 2: Clean up obsolete experimental comments in `ChatView.tsx`, `turnProcessGroup.ts`, `zh/shell.ts`, `en/shell.ts`**

1. `desktop/src/components/ChatView.tsx`:
   - Update JSDoc on `collapsibleTurnProcess?: boolean` to describe it as the turn-process folding mode (enabled on main chat, omitted on side chat) instead of "实验开关 `collapsible_turn_process`".
   - Update section header `// ---- 实验模式：可折叠执行过程（\`collapsible_turn_process\`）------------------` to `// ---- 可折叠执行过程（主对话流默认开启）----------------------------------------`.
2. `desktop/src/lib/turnProcessGroup.ts`:
   - Update top comment to remove `（\`collapsible_turn_process\` 实验开关）`.
3. `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts`:
   - Remove `（experimental \`collapsible_turn_process\`）` / `(experimental \`collapsible_turn_process\`)` from the `chat.turnProcess.*` section header comment.

- [ ] **Step 3: Update `desktop/src/App.test.tsx`**

In `desktop/src/App.test.tsx`:
1. Remove `collapsibleFlagEnabled: false,` from `state` and its mock entries in `flags/list` and `flags/set`.
2. Replace `describe("App collapsible_turn_process 实验开关", ...)` with:
   ```tsx
   describe("App 可折叠执行过程默认开启", () => {
     async function settle() {
       await waitFor(() =>
         expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
       );
     }

     const notify = (n: unknown) =>
       act(() => {
         for (const cb of state.notifHandlers) cb(n);
       });

     function seedProcessTurn() {
       notify({
         method: "items/completed",
         params: {
           thread_id: "t1",
           items: [
             { type: "userMessage", id: "user-t9", text: "重构这个模块" },
             { type: "thinking", id: "th1", text: "先看看依赖关系", redacted: false },
             {
               type: "toolCall",
               id: "tc1",
               call_id: "c1",
               name: "bash",
               input: { cmd: "ls" },
               status: "completed",
               result: "ok",
             },
             { type: "agentMessage", id: "final1", text: "最终报告：全部完成" },
           ],
         },
       });
     }

     const foldCount = () => document.querySelectorAll("[data-turn-process-fold]").length;

     it("无需实验开关：主对话流默认折叠已完成回合的过程项，点击可展开，设置实验功能页不再展示该开关", async () => {
       render(<App />);
       await settle();
       seedProcessTurn();
       await waitFor(() => expect(screen.getByText("最终报告：全部完成")).toBeTruthy());
       // 默认折叠：存在折叠区，过程项未挂载，最终报告可见。
       expect(foldCount()).toBe(1);
       expect(document.querySelector('[data-item-id="th1"]')).toBeNull();
       expect(document.querySelector('[data-item-id="tc1"]')).toBeNull();
       expect(document.querySelector('[data-item-id="final1"]')).not.toBeNull();

       // 点击折叠条展开：过程项出现。
       const toggle = document.querySelector(
         "[data-turn-process-top-toggle]",
       ) as HTMLButtonElement;
       fireEvent.click(toggle);
       await waitFor(() => {
         expect(document.querySelector('[data-item-id="th1"]')).not.toBeNull();
         expect(document.querySelector('[data-item-id="tc1"]')).not.toBeNull();
       });

       // 设置 -> 实验功能中不再出现 collapsible_turn_process 开关。
       fireEvent.click(screen.getByRole("button", { name: "设置" }));
       fireEvent.click(await screen.findByRole("tab", { name: "实验功能" }));
       expect(
         screen.queryByRole("checkbox", { name: "collapsible_turn_process 开关" }),
       ).toBeNull();
     });
   });
   ```

- [ ] **Step 4: Run TypeScript check and desktop tests; adapt any existing `App.test.tsx` cases affected by default folding**

Run (in `desktop/`):
```bash
npx tsc --noEmit && npx vitest run src/App.test.tsx src/components/ChatView.test.tsx src/components/TurnProcessFold.test.tsx src/hooks/handshakeRecovery.test.ts
```
If any pre-existing test in `App.test.tsx` fails solely because a completed turn's `thinking`/`toolCall` items are now folded by default inside `TurnProcessFold`, inspect each failure and update the test (e.g. expand `[data-turn-process-top-toggle]` first or test an active turn) while preserving the test's original intent. Re-run until 100% green.

- [ ] **Step 5: Commit Task 4**

```bash
git add desktop/src/App.tsx desktop/src/components/MainLayout.tsx desktop/src/components/ChatView.tsx desktop/src/lib/turnProcessGroup.ts desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/App.test.tsx
git commit -m "feat(desktop): enable collapsible turn process by default in main chat"
```

---

### Task 5: Update Project Management Docs & Run Full Verification

**Files:**
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Docs-only updates recording completion criteria and updated module counts.

- [ ] **Step 1: Update `docs/project-management/yi-agent-flags.md`, `desktop.md`, and `README.md`**

1. `docs/project-management/yi-agent-flags.md`: add a `[x]` graduation section for `collapsible_turn_process` (2026-12-30, removed from `REGISTRY` and added to `graduated_flags_are_not_re_registered`) with verification command `cargo nextest run --all-features -p yi-agent-flags`.
2. `docs/project-management/desktop.md`: add a `[x]` section for `collapsible_turn_process` graduation to default-on in main chat + `TurnProcessFold` `·` separator between duration and tool-call count, referencing the spec and plan with verification commands.
3. `docs/project-management/README.md`: update the completed counts for `yi-agent-flags` and `desktop` to match the `[x]` items in each module file.

- [ ] **Step 2: Run full desktop test suite, build, and visual screenshot check**

Run (in `desktop/`):
```bash
npm test && npm run build && npm run shot -- --page turn-process-fold
```
Inspect the generated screenshot in `.artifacts/shots/` using `view_image` to verify the `·` separator renders cleanly in both light and dark themes (keeping in mind headless Chrome does not replace WKWebView native verification).

- [ ] **Step 3: Run full Rust CI gate**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast && just ci
```
Expected: All gates green.

- [ ] **Step 4: Commit Task 5**

```bash
git add docs/project-management/yi-agent-flags.md docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(progress): record collapsible_turn_process graduation and separator polish"
```
