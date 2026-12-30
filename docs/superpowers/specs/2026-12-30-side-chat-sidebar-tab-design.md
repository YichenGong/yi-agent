# Side Chat 集成至右侧工作区（启动器卡片 + 标签页）设计规格

## 1. 背景与目标

当前桌面端（`!isMobile`）的 `SideChatPanel` 在 `MainLayout.tsx` 中与右侧工作区 `ThreadDetailPanel` 互斥共享右侧分栏槽位：打开 Side Chat 会强制关闭并替换整个 `ThreadDetailPanel`，展开 `ThreadDetailPanel` 或点击子 agent / 推理速度标签又会强制销毁 Side Chat。这使得用户无法同时使用文件浏览、子 agent 追踪、实时预览与侧边聊天，也无法从右侧工作区直接发起 Side Chat。

本次改动目标：
1. 将 Side Chat 作为右侧工作区 `ThreadDetailPanel` 中的一个**启动器卡片**（`WorkspaceNewTab`）和一个**单例标签页**（`SingletonTabKind: "side_chat"`）。
2. 采用**标签即会话**的生命周期语义：只要 `side_chat` 标签打开，切去其他标签或收起整个右侧栏时旁问会话继续保活（后台接收流式输出、保留草稿与滚动位置）；仅当关闭 `side_chat` 标签、执行 `/back` / `/side-close`、服务端推送 `side/closed` 或切换主会话/项目/槽位时销毁旁问。
3. 去掉 `SideChatPanel` 独立面板的外层固定宽度 `<aside>` 与内部顶栏（标题、`/side` 徽标、关闭按钮），直接嵌入标签内容区，与 `files` / `subagents` / `processes` 等标签保持一致的视觉层次，并复用右侧栏的拖拽宽度持久化。
4. 彻底移除桌面端 Side Chat 与 `ThreadDetailPanel` 的互斥逻辑。

### 非目标
- **移动端（`isMobile`）行为不变**：移动端没有右侧工作区，维持现有的整页 `SideBackBar` 切换模式与主输入框内旁支反馈。
- **后端 RPC 协议与单活模型不变**：继续复用 `useSideSession` 的 4 个 RPC（`side/open`、`side/turnStart`、`side/turnInterrupt`、`side/close`）与 3 条定向通知，不改为多条并发旁问。

---

## 2. 全局约束

- **图标规范**：只使用内联 `<svg>`（24×24 网格、`currentColor` 描边、`aria-hidden="true"`），不引入第三方图标库；跟随语义色 token 自动适配明暗主题。
- **i18n 规范**：所有用户可见文案与无障碍标签须同步补齐中英文（`desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts`）。
- **测试命令**：前端单测在 `desktop/` 下使用 `npx vitest run <file>`，类型检查使用 `npm run typecheck`（或 `npx tsc --noEmit`），最终交付遵循 `CLAUDE.md` 的 CI 门禁。
- **向后兼容**：保留 `data-testid="side-chat-panel"`、`data-testid="side-chat-input"` 与 `data-testid="side-quote-card"`，确保既有集成测试与交互断言平滑迁移。

---

## 3. 架构与组件设计

### 3.1 工作区标签引擎（`desktop/src/hooks/useWorkspaceTabs.ts`）
- `SingletonTabKind` 扩展为：
  ```ts
  export type SingletonTabKind =
    | "files"
    | "subagents"
    | "processes"
    | "inference"
    | "preview"
    | "side_chat";
  ```
- 复用现有 `openSingletonTab`、`closeTab`、`removeSingletonTab`、`removeSingletonTabEverywhere`，无需为 `side_chat` 增加特判。

### 3.2 图标与 i18n（`FileIcons.tsx` & `shell.ts`）
- `desktop/src/components/files/FileIcons.tsx`：
  - `FileIconKind` 自动包含 `SingletonTabKind` 新增的 `"side_chat"`。
  - 在 `GLYPHS` 中新增 `side_chat` 内联 SVG（圆角对话气泡 + 两条短横线，24×24 网格，与其余图标风格一致）。
- `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts`：
  - 新增 `"app.detail.tab.sideChat"`：中文 `"侧边聊天"` / 英文 `"Side chat"`。
  - 新增 `"app.workspace.card.sideChat.desc"`：中文 `"在不打断主对话的情况下就当前上下文旁问"` / 英文 `"Ask follow-up questions alongside the main conversation"`。

### 3.3 启动器卡片（`desktop/src/components/WorkspaceNewTab.tsx`）
- `WorkspaceNewTabProps` 新增：
  - `showSideChat?: boolean`（默认 `false`）。
- `CARD_SPECS` 中新增 `side_chat` 卡片，排在 `processes` 之后、`inference` 之前（`files` → `subagents` → `processes` → `side_chat` → `inference` → `preview`）：
  ```ts
  {
    kind: "side_chat",
    icon: "side_chat",
    titleKey: "app.detail.tab.sideChat",
    descKey: "app.workspace.card.sideChat.desc",
  }
  ```
- `enabled.side_chat = showSideChat`：当宿主声明支持 `side_conversation_v2` 时显示该卡片，不支持时隐藏（与 `showInference` / `showPreview` 门控模式一致）。

### 3.4 内嵌式 `SideChatPanel`（`desktop/src/components/SideChatPanel.tsx`）
- 去掉外层 `<aside className="... w-[400px] max-w-[45vw] shrink-0 ... border-l border-line bg-surface">` 与内部 `<header>`（标题、`/side` 徽标、关闭按钮）。
- 根容器改为：
  ```tsx
  <div
    data-testid="side-chat-panel"
    aria-label={t("chat.quote.sideTitle")}
    className="flex min-h-0 flex-1 flex-col bg-surface"
  >
  ```
- Props 调整：
  - 移除 `onClose`（关闭由外层标签条的 `✕` 负责）。
  - 新增 `active?: boolean`（默认 `true`）：仅在 `active === true` 时触发输入框自动聚焦（`useEffect` 依赖 `[active, side?.sideId, pendingSideQuote, quoteRevision]`），避免 `side_chat` 在后台保活时静默抢走其他标签或主输入框的焦点。
- 保留其余全部功能：只读旁支 `ChatView`（`enableTextSelection={false}`）、`SessionErrorBanner`、`notice`、`blockedReason`、待发引用卡片 `side-quote-card`、`side-chat-input` 与 `sideInputPolicy` 命令路由。

### 3.5 右侧工作区面板（`desktop/src/components/ThreadDetailPanel.tsx`）
- `TAB_LABEL_KEYS` 新增 `side_chat: "app.detail.tab.sideChat"`。
- `ThreadDetailPanel` props 新增：
  - `sideChatEnabled?: boolean`（默认 `false`），透传给 `WorkspaceNewTab` 的 `showSideChat`。
  - `sideChatProps?: Omit<SideChatPanelProps, "active">`。
  - `onOpenSideChat?: () => void`：当用户从 `WorkspaceNewTab` 点击 `side_chat` 卡片时，在 `openSingletonTab("side_chat")` 后调用，触发按需 `side/open`。
  - `onCloseSideChat?: () => void`：当用户点击 `side_chat` 标签的关闭 `✕` 时，在 `closeTab(tab.id)` 后调用，触发 `side/close` 并清空待发引用。
- **保活挂载**：
  ```tsx
  const sideChatTabOpen = tabs.some((tab) => tab.kind === "side_chat");
  const showSideChatHost = sideChatEnabled && sideChatProps !== undefined && sideChatTabOpen;
  ```
  当 `showSideChatHost` 为真时挂载：
  ```tsx
  <div
    key={`side-chat-${threadId}`}
    data-side-chat-pane-host=""
    className={activeKind === "side_chat" ? "flex min-h-0 flex-1 flex-col" : "hidden"}
  >
    <SideChatPanel {...sideChatProps} active={activeKind === "side_chat"} />
  </div>
  ```
  切到其他标签时外层置 `hidden` 不卸载；收起整个右侧栏（`panelOpen = false`）时，会话状态仍在 `useSideSession` 中保活，重新展开右侧栏即可继续查看与对话。
- **运行态指示**：当 `tab.kind === "side_chat"` 且 `sideChatProps?.side?.running` 为真时，在标签标题旁渲染轻量运行状态指示点（与 `file` 标签的 `data-dirty-dot` 同规格圆点，使用 `animate-pulse bg-accent-solid`，`data-side-running-dot=""`），便于用户在其他标签页工作时一眼感知旁问仍在生成。

---

## 4. 生命周期双向同步与状态收敛

### 4.1 打开路径（均打开右栏并激活 `side_chat` 标签）
1. **启动器卡片点击**：用户在 `WorkspaceNewTab` 点击 `side_chat` 卡片 → `openSingletonTab("side_chat")` + 调用 `onOpenSideChat()` → 若 `sideSession.active === null && sideSession.phase === "idle"`，调用 `void sideSession.open("")`。
2. **划词「在侧边聊天中提问」（`App.tsx` `askInSideChat`）**：
   - 写入 `pendingSideQuote`、递增 `sideQuoteRevision`。
   - 桌面端（`!isMobile`）：不再调用 `closeSubagentPanel()`，改为 `sess.setPanelOpen(true)` + `workspaceTabsRef.current.openSingletonTab("side_chat")`。
   - 若 `side.active === null && side.phase === "idle"`，调用 `void side.open("")`。
3. **`/side [首问]` 命令（`useSideCommands.ts`）**：
   - 替换原 `closeDetailPanel?: () => void` 为 `openSideTab?: () => void`。
   - 桌面端在 `openSide(question)` 中先调用 `openSideTab?.()`（展开右栏并激活 `side_chat` 标签），再调用 `sideSessionRef.current.open(question)`。
   - 若在已有旁问时再次输入 `/side`（无首问），桌面端同样调用 `openSideTab?.()` 把右栏切回并聚焦 `side_chat` 标签。

### 4.2 关闭与销毁路径（标签即会话）
1. **点标签 `✕`**：`ThreadDetailPanel` 的 `requestClose(tab)` 识别 `tab.kind === "side_chat"` → 执行 `closeTab(tab.id)` 并调用 `onCloseSideChat?.()` → `sideSessionRef.current.closeSide("tab-close")` + `setPendingSideQuote(null)`。
2. **点右栏右上角 `✕` 或顶部栏切换按钮收起右栏**：
   - 仅设置 `sess.panelOpen = false`（与关闭子 agent 选择态）。
   - **不调用** `closeSide`，**不移除** `side_chat` 标签；重新展开右栏时 `side_chat` 标签与旁问会话均原样保留。
3. **打开其他标签（子 agent、文件、后台进程、推理速度、实时演播台）或使用快捷键**：
   - 彻底删除 `App.tsx` 中的 `closeSideForPanel`。
   - 切换到其他标签时 `side_chat` 标签保持打开且旁问继续存活。
4. **外部销毁旁问（`/back`、`/side-close`、服务端 `side/closed`、切会话/草稿/删除会话）**：
   - 在 `App.tsx` 的 `prevSideIdRef` effect 中：当 `sideSession.active` 从非 `null` 变为 `null` 时，统一执行 `setPendingSideQuote(null)` 和 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat")`。
   - 在 `useSideSession` 的 `onClosed` 回调中也执行 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat")`，覆盖 `opening` 阶段被服务端关闭的边界。
   - 在 `navRev` 变化时（切主会话 / 切项目 / 切槽位），同步执行 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat")`，防止 `opening` 阶段切走后旧会话桶残留空的 `side_chat` 标签。
   - 若 `side/open` 失败（`active` 保持 `null`、`phase` 回到 `idle`、`error !== null`）：`side_chat` 标签**保持打开**，让用户在标签内看到 `SessionErrorBanner` 错误提示；用户点击标签 `✕` 手动关闭标签时清除错误（`sideSession.dismissError()`）。
5. **宿主能力不支持（`!composerConversation.supported`）**：
   - 新增与 `inferenceTelemetryEnabled` / `livePreviewEnabled` 对称的 effect：当 `!composerConversation.supported` 时调用 `workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat")`。

### 4.3 `MainLayout.tsx` 与 `composerFeedback` 收口
- `MainLayout.tsx`：
  - 删除 `sidePanelActive` 计算与互斥渲染分支，桌面端右侧统一只渲染 `ThreadDetailPanel`（条件：`sess.currentId && sess.panelOpen && !isMobile`）。
  - 顶部栏 `detailPanelToggleButton` 移除 `sidePanelActive` 特判，始终直接切换 `sess.panelOpen`。
  - 删除 `MainLayout.tsx` 对 `SideChatPanel` 的直接导入（现由 `ThreadDetailPanel` 渲染）。
- `App.tsx` `composerFeedback`：
  - 桌面端当 `activeSide !== null || sideSession.phase === "opening" || workspaceTabs.tabs.some((tab) => tab.kind === "side_chat")` 时返回 `null`，避免旁支错误/提示在主输入框与 `side_chat` 标签内重复显示。

---

## 5. 测试与验收标准

1. **单元测试**：
   - `desktop/src/hooks/useWorkspaceTabs.test.ts`：覆盖 `"side_chat"` 单例标签打开、复用、关闭与跨会话移除。
   - `desktop/src/components/WorkspaceNewTab.test.tsx`：覆盖 `showSideChat` 为真/假时卡片显隐与点击回调。
   - `desktop/src/components/SideChatPanel.test.tsx`：更新为无内部顶栏的嵌入式结构，验证 `active={false}` 时不抢焦点。
   - `desktop/src/components/ThreadDetailPanel.test.tsx`：覆盖 `side_chat` 卡片打开标签并触发 `onOpenSideChat`、切走其他标签时 `SideChatPanel` 保活且置 `hidden`、点标签 `✕` 触发 `onCloseSideChat`、运行中显示 `data-side-running-dot`。
   - `desktop/src/App.test.tsx`：将原有桌面端 `side-chat-panel` 互斥测试更新为多标签工作区行为——验证 `/side` 与划词提问自动打开右栏并激活 `side_chat` 标签、切去其他标签或收起右栏时旁问保活、关闭 `side_chat` 标签或 `/back` / `/side-close` / `side/closed` 时销毁旁问并移除标签、移动端整页 `SideBackBar` 行为不变。
2. **类型与全量前端测试**：
   - `cd desktop && npm run typecheck` 通过。
   - `cd desktop && npx vitest run` 全部通过。
3. **视觉检查**：
   - 启动器卡片网格排版正常、`side_chat` 标签内容无双层标题栏或双左边框。
