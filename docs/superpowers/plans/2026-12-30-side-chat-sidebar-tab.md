# Side Chat 集成至右侧工作区（卡片 + 标签页）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将桌面端 Side Chat 从与右侧详情栏互斥的独立分栏改造为右侧工作区（`ThreadDetailPanel`）中的一个启动器卡片与单例标签页（`side_chat`），实现「标签即会话」的保活生命周期。

**Architecture:** 在 `useWorkspaceTabs` 的 `SingletonTabKind` 中新增 `"side_chat"`，同步扩展 `FileIcons`、i18n 与 `WorkspaceNewTab` 门控卡片；将 `SideChatPanel` 改造为无内部顶栏的嵌入式视图，由 `ThreadDetailPanel` 按与 `files` / `preview` 一致的模式保活挂载；最后在 `App.tsx`、`MainLayout.tsx`、`useSideCommands.ts` 中移除桌面端左右互斥逻辑，并以幂等双向同步收口开/关/销毁生命周期（移动端整页 `SideBackBar` 行为不变）。

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest, Testing Library

## Global Constraints

- **图标规范**：仅使用内联 `<svg>`（24×24 网格、`currentColor` 描边、`aria-hidden="true"`），不引入第三方图标库。
- **i18n 规范**：所有新增用户可见文案须同时更新 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts`。
- **移动端不变**：`isMobile` 分支的整页 `SideBackBar` 切换与主输入区旁支反馈保持原样。
- **测试锚点兼容**：保留 `data-testid="side-chat-panel"`、`data-testid="side-chat-input"`、`data-testid="side-quote-card"`。
- **验证门禁**：在 `desktop/` 下运行 `npm run typecheck` 与 `npx vitest run`，最终按仓库 `CLAUDE.md` 要求通过对应 CI 检查。

---

### Task 1: 扩展工作区标签类型、图标与 i18n 文案

**Files:**
- Modify: `desktop/src/hooks/useWorkspaceTabs.ts:20-26`
- Modify: `desktop/src/components/files/FileIcons.tsx:46-116`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:143-162`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:125-144`
- Test: `desktop/src/hooks/useWorkspaceTabs.test.ts`

**Interfaces:**
- Consumes: `SingletonTabKind` in `desktop/src/hooks/useWorkspaceTabs.ts`, `FileIconKind` / `GLYPHS` in `desktop/src/components/files/FileIcons.tsx`
- Produces:
  - `SingletonTabKind` 包含 `"side_chat"`
  - `FileIconKind` 支持 `"side_chat"` 并在 `FileIcons.tsx` 中渲染内联 SVG
  - i18n 键 `"app.detail.tab.sideChat"` 与 `"app.workspace.card.sideChat.desc"`（中英双语）

- [ ] **Step 1: 在 `useWorkspaceTabs.test.ts` 中编写失败测试**

在 `desktop/src/hooks/useWorkspaceTabs.test.ts` 末尾添加测试用例，验证 `"side_chat"` 单例标签的打开、复用与跨会话清理：

```ts
describe("side_chat singleton tab", () => {
  it("opens, reuses, and removes side_chat across thread buckets", () => {
    const initial = createInitialWorkspaceState();
    const opened = openSingletonTab(initial, "side_chat");
    expect(opened.tabs).toHaveLength(1);
    expect(opened.tabs[0]?.kind).toBe("side_chat");
    expect(opened.activeTabId).toBe(opened.tabs[0]?.id);

    const reused = openSingletonTab(opened, "side_chat");
    expect(reused).toBe(opened);

    const buckets = new Map<string, ThreadWorkspaceState>([
      ["t1", opened],
      ["t2", openSingletonTab(openSingletonTab(createInitialWorkspaceState(), "files"), "side_chat")],
    ]);
    const cleaned = removeSingletonTabEverywhere(buckets, "side_chat");
    expect(cleaned.get("t1")?.tabs.some((t) => t.kind === "side_chat")).toBe(false);
    expect(cleaned.get("t2")?.tabs.some((t) => t.kind === "side_chat")).toBe(false);
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts`
Expected: FAIL（TypeScript 或测试报错：`"side_chat"` 不在 `SingletonTabKind` 联合类型中）

- [ ] **Step 3: 最小实现——更新 `SingletonTabKind`、图标与中英 i18n**

1. 在 `desktop/src/hooks/useWorkspaceTabs.ts` 中扩展 `SingletonTabKind`：

```ts
export type SingletonTabKind =
  | "files"
  | "subagents"
  | "processes"
  | "inference"
  | "preview"
  | "side_chat";
```

2. 在 `desktop/src/components/files/FileIcons.tsx` 的 `GLYPHS` 中新增 `side_chat` 气泡图标：

```tsx
  side_chat: (
    <>
      <path d="M5 6.5A2.5 2.5 0 0 1 7.5 4h9A2.5 2.5 0 0 1 19 6.5v6A2.5 2.5 0 0 1 16.5 15H11l-4 4v-4H7.5A2.5 2.5 0 0 1 5 12.5v-6Z" />
      <path d="M9 8.5h6" />
      <path d="M9 11.5h4" />
    </>
  ),
```

3. 在 `desktop/src/lib/i18n/messages/zh/shell.ts` 中新增：

```ts
  "app.detail.tab.sideChat": "侧边聊天",
  "app.workspace.card.sideChat.desc": "在不打断主对话的情况下就当前上下文旁问",
```

4. 在 `desktop/src/lib/i18n/messages/en/shell.ts` 中新增：

```ts
  "app.detail.tab.sideChat": "Side chat",
  "app.workspace.card.sideChat.desc": "Ask follow-up questions alongside the main conversation",
```

5. 检查 `desktop/src/components/ThreadDetailPanel.tsx` 的 `TAB_LABEL_KEYS` 与 `desktop/src/components/WorkspaceNewTab.tsx` 的 `enabled` 映射：由于它们使用 `Record<SingletonTabKind, ...>`，先在两处补齐 `side_chat` 占位/正式项以保持全仓类型编译通过：
   - `ThreadDetailPanel.tsx`: `side_chat: "app.detail.tab.sideChat",`
   - `WorkspaceNewTab.tsx`: `side_chat: false,`（Task 2 中接入 `showSideChat`）

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts src/lib/i18n/i18n.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useWorkspaceTabs.ts desktop/src/hooks/useWorkspaceTabs.test.ts desktop/src/components/files/FileIcons.tsx desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/WorkspaceNewTab.tsx
git commit -m "feat(desktop): add side_chat workspace tab kind, icon, and i18n keys"
```

---

### Task 2: 在 `WorkspaceNewTab` 启动器中新增「侧边聊天」卡片

**Files:**
- Modify: `desktop/src/components/WorkspaceNewTab.tsx:19-95`
- Test: `desktop/src/components/WorkspaceNewTab.test.tsx`

**Interfaces:**
- Consumes: Task 1 的 `SingletonTabKind`（含 `"side_chat"`）、`FileIcons` 的 `"side_chat"` 图标、`app.detail.tab.sideChat` / `app.workspace.card.sideChat.desc`
- Produces:
  - `WorkspaceNewTabProps` 新增 `showSideChat?: boolean`（默认 `false`）
  - 渲染 `data-workspace-card="side_chat"` 按钮，点击时调用 `onSelect("side_chat")`

- [ ] **Step 1: 在 `WorkspaceNewTab.test.tsx` 中编写失败测试**

在 `desktop/src/components/WorkspaceNewTab.test.tsx` 的 `describe("WorkspaceNewTab", ...)` 中添加：

```tsx
  it("hides the side_chat card by default and renders it when showSideChat is true", () => {
    renderLauncher({ showSideChat: false });
    expect(queryCard("side_chat")).toBeNull();

    cleanup();
    const { onSelect } = renderLauncher({ showSideChat: true });
    const sideCard = card("side_chat");
    expect(within(sideCard).getByText("Side chat")).toBeTruthy();
    expect(
      within(sideCard).getByText("Ask follow-up questions alongside the main conversation"),
    ).toBeTruthy();

    fireEvent.click(sideCard);
    expect(onSelect).toHaveBeenCalledWith("side_chat");
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/WorkspaceNewTab.test.tsx`
Expected: FAIL（`card side_chat not rendered`）

- [ ] **Step 3: 最小实现——在 `WorkspaceNewTab.tsx` 中接入 `showSideChat` 与卡片规格**

在 `desktop/src/components/WorkspaceNewTab.tsx` 中：
1. `WorkspaceNewTabProps` 新增 `showSideChat?: boolean;`。
2. `CARD_SPECS` 在 `processes` 与 `inference` 之间插入：

```ts
  {
    kind: "side_chat",
    icon: "side_chat",
    titleKey: "app.detail.tab.sideChat",
    descKey: "app.workspace.card.sideChat.desc",
  },
```

3. 解构参数中增加 `showSideChat = false`，并在 `enabled` 中设置 `side_chat: showSideChat`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/WorkspaceNewTab.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/WorkspaceNewTab.tsx desktop/src/components/WorkspaceNewTab.test.tsx
git commit -m "feat(desktop): add Side Chat launcher card to WorkspaceNewTab"
```

---

### Task 3: 将 `SideChatPanel` 改造为无顶栏嵌入式标签视图

**Files:**
- Modify: `desktop/src/components/SideChatPanel.tsx:1-265`
- Test: `desktop/src/components/SideChatPanel.test.tsx`

**Interfaces:**
- Consumes: `SideSession`, `PendingSideQuote`, `SideCommand`
- Produces:
  - `SideChatPanelProps` 移除 `onClose`，新增 `active?: boolean`（默认 `true`）
  - 根节点为 `<div data-testid="side-chat-panel" aria-label={t("chat.quote.sideTitle")} className="flex min-h-0 flex-1 flex-col bg-surface">`，不再渲染内部 `<header>`、`/side` 徽标与关闭按钮

- [ ] **Step 1: 在 `SideChatPanel.test.tsx` 中更新并新增测试**

1. 将首条测试 `"renders the header with title, /side badge and close button"` 改为验证嵌入式无顶栏容器：

```tsx
  it("renders as an embedded tab pane without an internal header or fixed width", () => {
    renderPanel();
    const panel = screen.getByTestId("side-chat-panel");
    expect(panel.tagName).toBe("DIV");
    expect(panel.className).toContain("flex-1");
    expect(panel.className).not.toContain("w-[400px]");
    expect(panel.className).not.toContain("border-l");
    expect(screen.queryByRole("heading", { name: "侧边聊天" })).toBeNull();
    expect(screen.queryByText("/side")).toBeNull();
    expect(screen.queryByRole("button", { name: "关闭侧边聊天" })).toBeNull();
  });

  it("only focuses the input when active is true", () => {
    const { rerender } = render(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={false}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    expect(document.activeElement).not.toBe(input);

    rerender(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={true}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    expect(document.activeElement).toBe(input);
  });
```

2. 清理 `SideChatPanel.test.tsx` 中 `renderPanel` 夹具里不再需要的 `onClose` prop。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx`
Expected: FAIL（当前 `SideChatPanel` 仍渲染 `<aside>` 与 `<header>` 且无 `active` 控制聚焦）

- [ ] **Step 3: 最小实现——改造 `SideChatPanel.tsx`**

在 `desktop/src/components/SideChatPanel.tsx` 中：
1. `SideChatPanelProps` 删除 `onClose: () => void;`，新增 `active?: boolean;`。
2. 解构参数移除 `onClose`，增加 `active = true`。
3. 聚焦 effect 改为仅在 `active` 为真时聚焦：

```tsx
  useEffect(() => {
    if (!active) return;
    inputRef.current?.focus();
  }, [active, side?.sideId, pendingSideQuote, quoteRevision]);
```

4. 根容器替换为：

```tsx
  return (
    <div
      data-testid="side-chat-panel"
      aria-label={t("chat.quote.sideTitle")}
      className="flex min-h-0 flex-1 flex-col bg-surface"
    >
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
        <ChatView ... />
      </div>
      ...
    </div>
  );
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/SideChatPanel.tsx desktop/src/components/SideChatPanel.test.tsx
git commit -m "refactor(desktop): embed SideChatPanel without internal header for workspace tab"
```

---

### Task 4: 在 `ThreadDetailPanel` 中挂载 `side_chat` 保活标签与生命周期回调

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx:40-55,161-238,364-488,600-630`
- Test: `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes: Task 1-3 的 `"side_chat"` 标签类型、`WorkspaceNewTab` 的 `showSideChat`、`SideChatPanel` 与 `SideChatPanelProps`
- Produces:
  - `ThreadDetailPanel` 新增 props：
    - `sideChatEnabled?: boolean`
    - `sideChatProps?: Omit<SideChatPanelProps, "active">`
    - `onOpenSideChat?: () => void`
    - `onCloseSideChat?: () => void`
  - 点击启动器 `side_chat` 卡片 → `openSingletonTab("side_chat")` + `onOpenSideChat?.()`
  - 点击 `side_chat` 标签关闭按钮 `✕` → `closeTab(tab.id)` + `onCloseSideChat?.()`
  - 保活宿主 `div[data-side-chat-pane-host]`：只要 `tabs` 包含 `side_chat` 且 `sideChatEnabled && sideChatProps`，保持挂载（非激活时 `hidden`）
  - 当 `sideChatProps?.side?.running` 为真时，在 `side_chat` 标签内渲染 `span[data-side-running-dot]`

- [ ] **Step 1: 在 `ThreadDetailPanel.test.tsx` 中编写失败测试**

在 `desktop/src/components/ThreadDetailPanel.test.tsx` 中新增 `describe("side_chat tab", ...)`：

```tsx
describe("ThreadDetailPanel side_chat tab", () => {
  it("opens side_chat from launcher card, keeps it mounted when switching tabs, and closes via tab close button", () => {
    const onOpenSideChat = vi.fn();
    const onCloseSideChat = vi.fn();
    const side: SideSession = {
      sideId: "side-1",
      parentId: "t1",
      hostKey: "local",
      status: "idle",
      items: [],
      draft: "keep me",
      usage: {
        total: { input: 0, output: 0, cache_creation: 0, cache_read: 0, reasoning: 0 },
        complete: true,
      },
      running: true,
      stopping: false,
      error: null,
      notice: null,
      closed: false,
    };

    renderDetailPanel({
      sideChatEnabled: true,
      onOpenSideChat,
      onCloseSideChat,
      sideChatProps: {
        side,
        phase: "open",
        pendingSideQuote: null,
        onClearQuote: vi.fn(),
        onSubmit: vi.fn().mockResolvedValue(true),
        onStop: vi.fn(),
        draft: "keep me",
        onDraftChange: vi.fn(),
      },
    });

    // 1. 从启动器点「侧边聊天」卡片
    fireEvent.click(document.querySelector('[data-workspace-card="side_chat"]')!);
    expect(onOpenSideChat).toHaveBeenCalledTimes(1);
    const host = document.querySelector("[data-side-chat-pane-host]") as HTMLElement;
    expect(host).toBeTruthy();
    expect(host.className).not.toContain("hidden");
    expect(document.querySelector("[data-side-running-dot]")).toBeTruthy();

    // 2. 新开一个标签并切到「子 agent」：side_chat 保持挂载但 hidden
    fireEvent.click(screen.getByRole("button", { name: "新建标签页" }));
    fireEvent.click(document.querySelector('[data-workspace-card="subagents"]')!);
    expect(host.className).toContain("hidden");

    // 3. 点 side_chat 标签的关闭按钮触发 onCloseSideChat 并卸载宿主
    const sideTab = document.querySelector('[data-tab-kind="side_chat"]')!;
    const closeBtn = sideTab.querySelector("[data-tab-close]")!;
    fireEvent.click(closeBtn);
    expect(onCloseSideChat).toHaveBeenCalledTimes(1);
    expect(document.querySelector("[data-side-chat-pane-host]")).toBeNull();
  });
});
```

（若 `ThreadDetailPanel.test.tsx` 的 helper 名与测试语言设置不同，按该文件顶部已有 helper 签名透传 `sideChatEnabled` / `sideChatProps` / `onOpenSideChat` / `onCloseSideChat`。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: FAIL（`ThreadDetailPanel` 尚未接入 `sideChatEnabled` / `sideChatProps` / 宿主渲染）

- [ ] **Step 3: 最小实现——更新 `ThreadDetailPanel.tsx`**

1. 导入 `SideChatPanel, { type SideChatPanelProps }`。
2. `ThreadDetailPanel` props 新增 `sideChatEnabled = false`、`sideChatProps`、`onOpenSideChat`、`onCloseSideChat`。
3. `requestClose` 在 `closeTab(tab.id)` 之后增加：

```tsx
    if (tab.kind === "side_chat") {
      onCloseSideChat?.();
    }
```

4. 在标签条渲染中，紧接 `tab.kind === "file" && tab.dirty` 后增加：

```tsx
                  {tab.kind === "side_chat" && sideChatProps?.side?.running ? (
                    <span
                      data-side-running-dot=""
                      aria-hidden="true"
                      className="size-1.5 shrink-0 animate-pulse rounded-full bg-accent-solid"
                    />
                  ) : null}
```

5. 计算保活宿主条件并在内容区挂载：

```tsx
  const sideChatTabOpen = tabs.some((tab) => tab.kind === "side_chat");
  const showSideChatHost =
    sideChatEnabled && sideChatProps !== undefined && sideChatTabOpen;
```

```tsx
        {showSideChatHost ? (
          <div
            key={`side-chat-${threadId}`}
            data-side-chat-pane-host=""
            className={activeKind === "side_chat" ? "flex min-h-0 flex-1 flex-col" : "hidden"}
          >
            <SideChatPanel {...sideChatProps} active={activeKind === "side_chat"} />
          </div>
        ) : null}
```

6. `WorkspaceNewTab` 传参更新为：

```tsx
          <WorkspaceNewTab
            onSelect={(kind) => {
              openSingletonTab(kind);
              if (kind === "side_chat") onOpenSideChat?.();
            }}
            showSideChat={sideChatEnabled}
            showInference={inferenceTelemetryEnabled}
            showPreview={livePreviewEnabled}
            activeSubagentCount={activeCount}
            activeProcessCount={activeProcesses}
          />
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx
git commit -m "feat(desktop): host keep-alive side_chat tab in ThreadDetailPanel"
```

---

### Task 5: 接入 `App.tsx` / `MainLayout.tsx` / `useSideCommands.ts` 生命周期同步并移除桌面端互斥

**Files:**
- Modify: `desktop/src/hooks/useSideCommands.ts:14-39,96-147`
- Modify: `desktop/src/App.tsx:965-1006,1087-1160,2705-2715,2790-2816,2980-2995,3017-3025,3260-3330`
- Modify: `desktop/src/components/MainLayout.tsx:75,545-590,1536-1660`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: Task 4 的 `ThreadDetailPanel` props（`sideChatEnabled`, `sideChatProps`, `onOpenSideChat`, `onCloseSideChat`）
- Produces:
  - `useSideCommands`: `UseSideCommandsDeps` 将 `closeDetailPanel?: () => void` 替换为 `openSideTab?: () => void`
  - 桌面端 `/side`、划词提问、启动器卡片均展开右栏并激活 `side_chat` 标签
  - 桌面端收起右栏或切其他标签均保持旁问存活；关闭 `side_chat` 标签、`/back`、`/side-close`、`side/closed`、切主会话/草稿/槽位、能力下线均幂等清理标签并销毁旁问

- [ ] **Step 1: 更新 `useSideCommands.ts`**

在 `desktop/src/hooks/useSideCommands.ts` 中：
1. 将 `UseSideCommandsDeps.closeDetailPanel` 改为 `openSideTab?: () => void;`。
2. `openSide` 中改为调用 `depsRef.current.openSideTab?.()` 后执行 `sideSessionRef.current.open(question)`。
3. 在 `runSideCommand` 的 `case "open"` 分支中，若 `sideSessionRef.current.active !== null`（旁问已存在且再次输入 `/side`），也调用 `depsRef.current.openSideTab?.()` 把右栏展开并聚焦到 `side_chat` 标签。

- [ ] **Step 2: 更新 `App.tsx` 的生命周期同步与去除互斥**

1. **删除 `closeSideForPanel`**，移除 `openSubagentTask`、`openInferenceTab`、`onOpenDetailTab` 中对 `closeSideForPanel()` 的调用。
2. **新增打开/关闭 `side_chat` 标签的稳定回调**：

```tsx
  const openSideChatTab = useCallback(() => {
    if (isMobile) return;
    sess.setPanelOpen(true);
    workspaceTabsRef.current.openSingletonTab("side_chat");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isMobile]);

  const openSideFromTab = useCallback(() => {
    const side = sideSessionRef.current;
    if (side.active === null && side.phase === "idle") {
      void side.open("");
    }
  }, []);

  const closeSideFromTab = useCallback(() => {
    const side = sideSessionRef.current;
    if (side.active !== null || side.phase === "opening") {
      side.closeSide("tab-close");
    } else if (side.error !== null) {
      side.dismissError();
    }
    setPendingSideQuote(null);
  }, []);
```

3. **更新 `askInSideChat`**：移除 `closeSubagentPanel()`，改为调用 `openSideChatTab()`。
4. **更新 `useSideCommands` 调用**：将 `closeDetailPanel: closeSubagentPanel` 替换为 `openSideTab: openSideChatTab`。
5. **统一清理 `side_chat` 标签（幂等收敛）**：
   - 在 `prevSideIdRef` effect 中（`sideSession.active` 从非 `null` 变为 `null`）：追加 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");`。
   - 在 `useSideSession` 的 `onClosed` 回调中：追加 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");`。
   - 新增 effect：当 `navRev` 变化（切换会话/项目/槽位）或 `!composerConversation.supported` 时调用 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");`。
6. **更新 `composerFeedback`**：桌面端若 `activeSide !== null || sideSession.phase === "opening" || workspaceTabs.tabs.some((tab) => tab.kind === "side_chat")`，返回 `null`（由标签内 `SideChatPanel` 承接反馈，不与主输入区重复）。
7. 将 `openSideFromTab` 与 `closeSideFromTab` 透传给 `MainLayout`。

- [ ] **Step 3: 更新 `MainLayout.tsx`**

1. 删除 `import { SideChatPanel } from "./SideChatPanel";`。
2. 删除 `sidePanelActive` 计算与 `detailPanelToggleButton` 中对 `sidePanelActive` 的特判，恢复直接控制 `sess.panelOpen`。
3. 右侧分栏统一只渲染 `ThreadDetailPanel`（条件：`sess.currentId && sess.panelOpen && !isMobile`），传入：

```tsx
              sideChatEnabled={composerConversation.supported}
              onOpenSideChat={onOpenSideFromTab}
              onCloseSideChat={onCloseSideFromTab}
              sideChatProps={{
                side: activeSide,
                phase: sideSessionRef.current.phase,
                openError: sideSessionRef.current.error,
                notice: activeSide?.notice ?? sideNotice,
                pendingSideQuote,
                quoteRevision: sideQuoteRevision,
                onClearQuote: onClearSideQuote,
                onSubmit: (text, rawDraft) =>
                  sideSessionRef.current.submit(text, rawDraft),
                onSideCommand: runSideCommand,
                supported: composerConversation.supported,
                canControl: sideCanControl,
                onStop: () => void sideSessionRef.current.stop(),
                onDismissError: () => sideSessionRef.current.dismissError(),
                draft: activeSide?.draft ?? "",
                onDraftChange: (text) => sideSessionRef.current.setDraft(text),
                structuralVersion: sideStructuralVersionValue,
                isRemote: isRemoteClient(),
              }}
```

- [ ] **Step 4: 更新 `App.test.tsx` 中的桌面端 Side Chat 集成测试并补充新场景**

1. 在 `desktop/src/App.test.tsx` 中定位原有依赖「关闭侧边聊天」按钮或右侧互斥逻辑的用例（搜索 `side-chat-panel` 与 `关闭侧边聊天`）：
   - 将点 `关闭侧边聊天` 按钮关闭旁问的断言更新为点击 `[data-tab-kind="side_chat"] [data-tab-close]` 关闭 `side_chat` 标签。
   - 将原「打开详情栏/切换其他标签时销毁 side chat」的互斥断言更新为「标签即会话」断言：
     - 打开 `side_chat` 后切到「子 agent」或「文件」标签 → `side-chat-panel` 仍在 DOM 中（外层 `hidden`），且**不**发送 `side/close`。
     - 点击顶部栏右栏收起按钮收起整个右栏 → **不**发送 `side/close`；重新展开右栏后 `side_chat` 标签与既有消息仍在。
     - 点击 `side_chat` 标签上的 `✕` → 发送 `side/close` 且移除 `side_chat` 标签。
     - 从启动器点 `[data-workspace-card="side_chat"]` → 打开 `side_chat` 标签并发送 `side/open`。
     - 执行 `/back`、`/side-close` 或收到 `side/closed` 通知 → 自动移除 `side_chat` 标签。
2. 保持移动端（`isMobile`）的 `SideBackBar` 测试全部绿灯不变。

- [ ] **Step 5: 运行类型检查与全量前端测试**

Run:
```bash
cd desktop && npm run typecheck && npx vitest run src/App.test.tsx src/components/ThreadDetailPanel.test.tsx src/components/SideChatPanel.test.tsx src/components/WorkspaceNewTab.test.tsx src/hooks/useWorkspaceTabs.test.ts
```
再跑全量前端测试：
```bash
cd desktop && npx vitest run
```
Expected: 全部 PASS，0 type errors。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/hooks/useSideCommands.ts desktop/src/App.tsx desktop/src/components/MainLayout.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): integrate Side Chat as a keep-alive workspace tab and card"
```
