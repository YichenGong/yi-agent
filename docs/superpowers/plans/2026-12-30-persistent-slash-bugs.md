# `/persistent` Slash Command Bug Fixes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix all four `/persistent` slash-command bugs across Desktop (draft-thread support + non-silent draft slash errors, desktop right-pane side-chat false block, remote cold-thread activation) and TUI (empty-popup Enter fallback to known slash commands so flag-off shows the gate notice instead of "unknown command").

**Architecture:** Extend Desktop's client-only `DraftThread` with an ephemeral `persistentMode?: boolean` flag that renders in `StatusBar` and flushes via `thread/setPersistentMode` immediately after `newThread` succeeds in `submitDraftThread`. Narrow the side-session block in `useComposerActions` to `isMobile`, add `ensureRuntimeActiveRef` before remote `thread/setPersistentMode`, and in TUI `input_routing.rs` fall back to `SlashCommand::from_name` on the raw buffer when `CommandPopup::selected()` is `None`.

**Tech Stack:** TypeScript / React / Vitest (`desktop/`), Rust / Cargo (`yi-agent-rs/crates/yi-agent`).

## Global Constraints

- Do not modify or commit directly on `main`; work in a dedicated git worktree (`git worktree add .worktrees/<branch> -b fix/persistent-slash-bugs`).
- Never persist `DraftThread.persistentMode` into `newThreadDefaults`; entering a new draft thread must always initialize `persistentMode: false`.
- Keep Desktop i18n keys strictly aligned between `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts`.
- Do not change the `thread/start` RPC schema; flush draft persistent mode through the existing `thread/setPersistentMode` RPC before `turn/start`.
- Follow TDD strictly: write failing tests and observe RED before implementing each fix.
- Before committing, run `cd desktop && npx tsc --noEmit && npx vitest run` and `cd yi-agent-rs && cargo fmt --all && just ci-fast`.

---

### Task 1: Desktop Draft-Thread `/persistent`, Side-Pane Isolation & Remote Cold Activation

**Files:**
- Modify: `desktop/src/lib/draftThread.ts:19-32`
- Modify: `desktop/src/hooks/useDraftThreadLifecycle.ts:144-152`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:63-69`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:43-49`
- Modify: `desktop/src/hooks/useComposerActions.ts:441-447,590-638,744-786`
- Modify: `desktop/src/components/MainLayout.tsx:1510-1528`
- Test: `desktop/src/hooks/useComposerActions.test.tsx:1701-1725`

**Interfaces:**
- Consumes: `DraftThread`, `ComposerActionsDeps` (`draftThread`, `updateDraft`, `setDraftError`, `clearDraft`, `isMobile`, `sideSessionRef`, `ensureRuntimeActiveRef`, `persistentModeFlagEnabled`).
- Produces: `DraftThread.persistentMode?: boolean`, i18n keys `app.persistentNotReady` and `app.draftSlashNeedsMessage`, draft-aware `onSlashCommand` and `submitDraftThread`, draft-aware `MainLayout` `persistentBadge`.

- [ ] **Step 1: Extend `DraftThread` type with `persistentMode?: boolean`**

Edit `desktop/src/lib/draftThread.ts`:

```ts
  /** 行内链接状态。 */
  links: DraftInlineLink[];
  /**
   * 草稿态下通过 `/persistent` 预开的会话级持久模式（仅对本次新建会话生效，
   * 不写入新会话全局默认；首条消息建线成功后下发 `thread/setPersistentMode`）。
   */
  persistentMode?: boolean;
}
```

- [ ] **Step 2: Write failing tests in `desktop/src/hooks/useComposerActions.test.tsx`**

In `describe("useComposerActions /persistent", ...)`, update the existing side-session test to pass `isMobile: true` and add the 5 new test cases right after it:

```tsx
  it("移动端整页旁支会话里拒绝受理（旁支没有自己的持久模式）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({
      store,
      isMobile: true,
      sideSessionRef: { current: { active: { id: "side-1" } } } as never,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(noticeTexts(store)).toContain("app.persistentInSide");
  });

  it("桌面端右侧旁支面板开启时，主输入框的 /persistent 仍对主会话生效", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({
      store,
      isMobile: false,
      sideSessionRef: { current: { active: { id: "side-1" } } } as never,
    });
    requestSpy(deps).mockResolvedValueOnce({ enabled: true });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t1",
      enabled: true,
    });
    expect(store.peek("t1")?.persistentMode).toBe(true);
  });

  it("远端冷会话执行 /persistent 前先轻量激活运行环境，未就绪则取消", async () => {
    const originalTauri = (window as unknown as { __TAURI_INTERNALS__?: unknown })
      .__TAURI_INTERNALS__;
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example/ws", token: "yia_x" }),
    );
    try {
      const store = new ThreadStore();
      seedIdle(store);
      store.setRuntimeState("t1", "cold", null);
      const activate = vi.fn(async () => false);
      const deps = makeDeps({
        store,
        ensureRuntimeActiveRef: { current: activate },
      });
      const { result } = renderHook(() => useComposerActions(deps));

      let ok = true;
      await act(async () => {
        ok = await result.current.onSlashCommand("persistent", "on");
      });

      expect(activate).toHaveBeenCalledWith("t1");
      expect(ok).toBe(false);
      expect(requestSpy(deps)).not.toHaveBeenCalled();
      expect(noticeTexts(store)).toContain("app.persistentNotReady");

      activate.mockResolvedValueOnce(true);
      requestSpy(deps).mockResolvedValueOnce({ enabled: true });
      await act(async () => {
        ok = await result.current.onSlashCommand("persistent", "on");
      });
      expect(ok).toBe(true);
      expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
        threadId: "t1",
        enabled: true,
      });
    } finally {
      (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ =
        originalTauri;
    }
  });

  it("草稿态下 /persistent 可切换（无参 / on / off），并在首条消息建会话后下发 RPC", async () => {
    const store = new ThreadStore();
    let draftState: DraftThread = {
      cwd: "/tmp/ws",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "/persistent",
      links: [],
      persistentMode: false,
    };
    const setDraftError = vi.fn();
    const updateDraft = vi.fn((updater: (d: DraftThread) => DraftThread) => {
      draftState = updater(draftState);
    });
    const newThread = vi.fn(async () => {
      store.seed([summary("t-new")]);
      store.select("t-new");
      store.setSyncState("t-new", "synced");
      store.setRuntimeState("t-new", "active", null);
      return "t-new";
    });
    const deps = makeDeps({
      store,
      draftThread: draftState,
      updateDraft,
      setDraftError,
      clearDraft: vi.fn(),
      newThread,
    });
    const { result, rerender } = renderHook((d: ComposerActionsDeps) => useComposerActions(d), {
      initialProps: deps,
    });

    let ok = false;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", null);
    });
    expect(ok).toBe(true);
    expect(draftState.persistentMode).toBe(true);
    expect(setDraftError).toHaveBeenLastCalledWith(null);

    rerender({ ...deps, draftThread: draftState });
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "off");
    });
    expect(ok).toBe(true);
    expect(draftState.persistentMode).toBe(false);

    rerender({ ...deps, draftThread: draftState });
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });
    expect(ok).toBe(true);
    expect(draftState.persistentMode).toBe(true);

    rerender({ ...deps, draftThread: { ...draftState, text: "start long task" } });
    requestSpy(deps)
      .mockResolvedValueOnce({ models: [] })
      .mockResolvedValueOnce({ enabled: true })
      .mockResolvedValueOnce({});

    let sent = false;
    await act(async () => {
      sent = await result.current.send("start long task");
    });
    expect(sent).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t-new",
      enabled: true,
    });
    expect(store.peek("t-new")?.persistentMode).toBe(true);
    const methods = requestSpy(deps).mock.calls.map((call) => call[0]);
    expect(methods.indexOf("thread/setPersistentMode")).toBeGreaterThan(-1);
    expect(methods.indexOf("thread/setPersistentMode")).toBeLessThan(
      methods.indexOf("turn/start"),
    );
  });

  it("草稿态下 /persistent 在实验开关关闭或参数非法时通过 setDraftError 给出提示", async () => {
    const store = new ThreadStore();
    const draftState: DraftThread = {
      cwd: "/tmp/ws",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "/persistent",
      links: [],
      persistentMode: false,
    };
    const setDraftError = vi.fn();
    const depsOff = makeDeps({
      store,
      draftThread: draftState,
      setDraftError,
      persistentModeFlagEnabled: false,
    });
    const { result, rerender } = renderHook((d: ComposerActionsDeps) => useComposerActions(d), {
      initialProps: depsOff,
    });

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });
    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenCalledWith("app.persistentFlagOff");

    rerender({ ...depsOff, persistentModeFlagEnabled: true });
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "bogus");
    });
    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenLastCalledWith("app.persistentInvalidArg");
  });

  it("草稿态下输入其它 slash 命令给出可见提示而不是静默无反应", async () => {
    const store = new ThreadStore();
    const draftState: DraftThread = {
      cwd: "/tmp/ws",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "/usage",
      links: [],
    };
    const setDraftError = vi.fn();
    const deps = makeDeps({
      store,
      draftThread: draftState,
      setDraftError,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("usage", null);
    });
    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenCalledWith("app.draftSlashNeedsMessage");
  });
```

- [ ] **Step 3: Run tests to verify RED**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx -t "persistent|草稿态"`
Expected: FAIL on all 5 newly added tests.

- [ ] **Step 4: Add aligned i18n keys and initialize `persistentMode: false` on new drafts**

1. Edit `desktop/src/lib/i18n/messages/zh/shell.ts` after `"app.persistentInSide"`:

```ts
  "app.persistentNotReady": "运行环境尚未就绪，切换持久模式已取消",
  "app.draftSlashNeedsMessage": "请先发送一条消息创建会话后再使用 /{name}",
```

2. Edit `desktop/src/lib/i18n/messages/en/shell.ts` after `"app.persistentInSide"`:

```ts
  "app.persistentNotReady": "Runtime not ready; persistent mode toggle cancelled",
  "app.draftSlashNeedsMessage": "Send a message to start the session before using /{name}",
```

3. Edit `desktop/src/hooks/useDraftThreadLifecycle.ts` in `enterDraftThread`:

```ts
    const draft: DraftThread = {
      cwd,
      mode: defaults.mode ?? "normal",
      modelRef: defaults.modelRef ?? null,
      reasoningEffort: defaults.reasoningEffort ?? null,
      text: "",
      links: [],
      persistentMode: false,
    };
```

- [ ] **Step 5: Implement Desktop fixes in `useComposerActions.ts` and `MainLayout.tsx`**

1. In `desktop/src/hooks/useComposerActions.ts` (`onSlashCommand` entry):

```ts
  const onSlashCommand = async (name: string, args: string | null): Promise<boolean> => {
    const id = store.currentId;
    const c = clientRef.current;
    if (!id) {
      if (!draftThread) return false;
      if (name === "persistent") {
        if (persistentModeFlagEnabled !== true) {
          setDraftError(tr("app.persistentFlagOff"));
          return false;
        }
        const rawArg = (args ?? "").trim().toLowerCase();
        let want: boolean;
        if (rawArg === "") {
          want = !(draftThread.persistentMode === true);
        } else if (rawArg === "on") {
          want = true;
        } else if (rawArg === "off") {
          want = false;
        } else {
          setDraftError(tr("app.persistentInvalidArg"));
          return false;
        }
        setDraftError(null);
        updateDraft?.((d) => ({ ...d, persistentMode: want }));
        return true;
      }
      setDraftError(tr("app.draftSlashNeedsMessage", { name }));
      return false;
    }
    if (!c) return false;
```

2. In `desktop/src/hooks/useComposerActions.ts` (`case "persistent"`):
   - Change `if (sideSessionRef.current.active !== null)` to `if (isMobile && sideSessionRef.current.active !== null)`.
   - Before `try { const r = await c.request<...>("thread/setPersistentMode", ...); }`, add:

```ts
        if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id))) {
          accepted = false;
          session.notice(tr("app.persistentNotReady"));
          break;
        }
```

3. In `desktop/src/hooks/useComposerActions.ts` (`submitDraftThread`):
   - Before `updateDraft?.(...)`, capture:

```ts
    const wantPersistent =
      draftThread.persistentMode === true && persistentModeFlagEnabled === true;
```

   - Immediately after `clearDraft?.();` and before `return sendInner(...)`, add:

```ts
    if (wantPersistent) {
      try {
        const r = await c.request<{ enabled?: boolean }>("thread/setPersistentMode", {
          threadId: newId,
          enabled: true,
        });
        const enabled = typeof r?.enabled === "boolean" ? r.enabled : true;
        store.mutateThread(newId, (v) => {
          v.persistentMode = enabled;
          if (!enabled) v.sleeping = null;
        });
      } catch (e) {
        store.mutateSession(newId, (s) => {
          s.notice(tr("app.persistentFailed", { error: formatError(e) }));
        });
      }
    }
```

4. In `desktop/src/components/MainLayout.tsx` (`StatusBar` `persistentBadge` prop):

```tsx
              persistentBadge={
                sideViewActive
                  ? null
                  : draftActive
                    ? draftThread?.persistentMode
                      ? { mode: "persistent" }
                      : null
                    : current === null
                      ? null
                      : current.sleeping !== null
                        ? {
                            mode: "sleeping",
                            seconds: current.sleeping.seconds,
                            ...(current.sleeping.reason !== undefined
                              ? { reason: current.sleeping.reason }
                              : {}),
                          }
                        : current.persistentMode
                          ? { mode: "persistent" }
                          : null
              }
```

- [ ] **Step 6: Run Desktop tests and typecheck**

Run: `cd desktop && npx tsc --noEmit && npx vitest run`
Expected: PASS (0 TS errors, all Desktop tests including i18n alignment green).

- [ ] **Step 7: Commit Task 1**

```bash
git add desktop/src/lib/draftThread.ts \
  desktop/src/hooks/useDraftThreadLifecycle.ts \
  desktop/src/lib/i18n/messages/zh/shell.ts \
  desktop/src/lib/i18n/messages/en/shell.ts \
  desktop/src/hooks/useComposerActions.ts \
  desktop/src/hooks/useComposerActions.test.tsx \
  desktop/src/components/MainLayout.tsx
git commit -m "fix(desktop): support /persistent in draft threads and fix side/cold guards"
```

---

### Task 2: TUI Empty-Popup Enter Fallback to Known Slash Commands

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs:597-635`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs:13860-13870`

**Interfaces:**
- Consumes: `SlashCommand::from_name`, `TuiApp::execute_slash_command`, `sync_command_popup`.
- Produces: Correct `KeyCode::Enter` routing when `CommandPopup` is open with empty filtered candidates.

- [ ] **Step 1: Write failing keypress regression test in `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`**

Add right after `persistent_slash_is_rejected_when_the_flag_is_off`:

```rust
/// 真实主循环路径：实验开关关闭时逐字输入 `/persistent` 并同步弹窗（候选为空但弹窗仍打开），
/// 按 Enter 不得误报「未知命令」，而应提示实验开关未启用；真正未知的 `/nonexistentcmd` 仍报未知命令。
#[test]
fn persistent_slash_via_keypress_with_popup_when_flag_is_off_shows_flag_notice() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(8);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.env.persistent_flag_gate = std::sync::Arc::new(|| false);
    let frame = test_frame(0, 80, 24, 80);

    for ch in "/persistent".chars() {
        app.handle_key(make_key(KeyCode::Char(ch), KeyModifiers::NONE), &frame);
        sync_command_popup(
            &app.main_input.buffer,
            &mut app.popups.popup,
            crate::tui::slash::CommandScope::Main,
            app.persistent_flag_enabled(),
        );
    }
    assert!(
        app.popups.popup.is_some(),
        "输入 /persistent 后弹窗仍处于打开态（仅候选为空）"
    );

    let outcome = app.handle_key(make_key(KeyCode::Enter, KeyModifiers::NONE), &frame);
    assert_eq!(outcome, KeyOutcome::None);
    assert!(app.main_input.buffer.is_empty(), "执行后应清空输入框");
    assert!(app.popups.popup.is_none(), "执行后应关闭补全弹窗");

    let labels = separator_labels(&app.main_history);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("实验开关") || l.contains("persistent_mode")),
        "必须提示实验开关未启用: {labels:?}"
    );
    assert!(
        !labels.iter().any(|l| l.contains("未知命令")),
        "不得落入未知命令: {labels:?}"
    );

    // 真正未知的命令经同一条弹窗空候选路径仍应报未知命令。
    for ch in "/nonexistentcmd".chars() {
        app.handle_key(make_key(KeyCode::Char(ch), KeyModifiers::NONE), &frame);
        sync_command_popup(
            &app.main_input.buffer,
            &mut app.popups.popup,
            crate::tui::slash::CommandScope::Main,
            app.persistent_flag_enabled(),
        );
    }
    app.handle_key(make_key(KeyCode::Enter, KeyModifiers::NONE), &frame);
    let labels = separator_labels(&app.main_history);
    assert!(
        labels.iter().any(|l| l.contains("未知命令: /nonexistentcmd")),
        "真正未知命令仍须报未知命令: {labels:?}"
    );
}
```

- [ ] **Step 2: Run test to verify RED**

Run: `cd yi-agent-rs && cargo test -p yi-agent persistent_slash_via_keypress_with_popup_when_flag_is_off_shows_flag_notice`
Expected: FAIL because `labels` contains `"未知命令: /persistent"` instead of the flag notice.

- [ ] **Step 3: Implement minimal fallback in `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`**

In the `KeyCode::Enter` arm inside `if popup.is_some()` (around lines 601–634), update the `else` branch when `selected` is `None`:

```rust
                        if let Some(cmd) = selected {
                            // Check if buffer has args (text after command name)
                            let buffer = &input.buffer;
                            let cmd_full = format!("/{}", cmd.name());
                            let args = if buffer.len() > cmd_full.len() {
                                Some(&buffer[cmd_full.len()..])
                            } else {
                                None
                            };
                            let args_str =
                                args.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                            *popup = None;
                            input.clear();
                            return self.execute_slash_command(cmd, args_str, frame);
                        } else {
                            // 弹窗候选为空（例如实验开关关闭隐藏了 `/persistent`）：先按原文本
                            // 检查是否为已知命令，命中则交由 `execute_slash_command` 输出门控提示，
                            // 避免误报「未知命令」。
                            let trimmed = input.buffer.trim_start();
                            if let Some(rest) = trimmed.strip_prefix('/') {
                                let name = rest.split_whitespace().next().unwrap_or("");
                                if let Some(cmd) = SlashCommand::from_name(name) {
                                    let args_str = rest
                                        .get(name.len()..)
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty());
                                    *popup = None;
                                    input.clear();
                                    return self.execute_slash_command(cmd, args_str, frame);
                                }
                            }
                            // No command selected (empty filter) — show error
                            // Not routed through `DeliveredInterjections`: this text never
                            // reaches the agent, so queuing it would make it look
                            // like a pending prompt.
                            let text = input.take_submitted();
                            *popup = None;
                            history.push(
                                HistoryCell::Separator {
                                    label: Some(format!("未知命令: {}", text)),
                                },
                                history_width,
                            );
                            return KeyOutcome::None;
                        }
```

- [ ] **Step 4: Run TUI tests and formatting / CI-fast verification**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent persistent_slash && cargo fmt --all && just ci-fast
```
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs \
  yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "fix(tui): route empty-popup known slash commands through execute_slash_command"
```
