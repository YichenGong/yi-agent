# `/side` 返回栏重设计（轻量顶部上下文栏）

## 背景与问题

当前进入 `/side` 旁问视图后，顶部渲染的 `SideBackBar`（`desktop/src/components/SideBackBar.tsx`）采用的是旧版样式：

- 贴在主区域最左上角，宽度硬订阅左侧栏宽度（`sidebarWidth`），与下方居中 `max-w-3xl` 的聊天正文列不对齐；
- 外观是一块无边框 `bg-raised` 矩形块，配字符箭头 `←`，既没有和当前应用的新版圆角按钮 / 面包屑顶栏视觉语言统一，也容易在宽屏下显得像一块孤立浮在角落的灰砖。

## 目标

将 `SideBackBar` 重新设计为一条**轻量顶部上下文栏**，在保持全部交互与无障碍语义不变的前提下：

1. 视觉与下方 `ChatView` 的 `max-w-3xl` 正文列对齐，并与 `SubagentTrace` / `ProcessDetail` 的轻量顶部面包屑风格一致；
2. 明确传达当前处于 `/side` 旁问上下文以及返回目标（主会话及其标题）；
3. 解除 `SideBackBar` 对左侧栏宽度 `sidebarWidth` 的耦合；
4. 在深色/浅色主题、桌面端宽屏与移动端窄屏下均保持清晰可读、不溢出、不破坏语义色对比度。

## 非目标

- 不改变 `/side` 的业务行为、退出协议（`closeSide("back")` 立即切回父会话并销毁旁问）、状态栏文案或键盘快捷键；
- 不新增新的国际化 key（继续复用 `chat.side.back`、`chat.side.backTitle`、`chat.side.backTitleNoParent`）；
- 不改动 `sidebarWidth.ts` 的现有导出（避免牵连无关的 `ThreadSidebar` 与其单测）。

## 设计方案

### 1. 布局结构

`SideBackBar` 保持挂在 `MainLayout.tsx` 中转录区（`ChatView`）正上方，作为一条 `shrink-0` 的轻量上下文顶栏：

- **外层容器**：`<header data-side-back-bar="" className="shrink-0 border-b border-line/70 px-4 py-2">`
  - 全宽细底边 `border-b border-line/70`，清晰区分上下文导航与下方消息流；
  - 水平内边距 `px-4`，与 `ChatView` 外层容器一致；
  - 移动端顶部已有 `.app-main` 预留安全距与汉堡按钮让位，本条位于转录区顶部，不与悬浮按钮重叠。
- **内层对齐容器**：`<div className="mx-auto flex w-full max-w-3xl items-center justify-between gap-3">`
  - 使用 `max-w-3xl` 与 `ChatView` 正文列和底部输入卡严格左右对齐。

### 2. 左侧区域：返回按钮 + 面包屑父会话标题

左侧使用 `<div className="flex min-w-0 items-center gap-1.5">` 包裹：

- **返回按钮**：
  - `type="button"`
  - `aria-label={t("chat.side.back")}`（保持稳定无障碍名「返回主会话」/ `"Back to main session"`，不把动态父标题拼进无障碍名）
  - `title`：有 `parentTitle` 时为 `t("chat.side.backTitle", { title: parentTitle })`，否则为 `t("chat.side.backTitleNoParent")`
  - 样式：`inline-flex shrink-0 -ml-2 items-center gap-1.5 rounded-lg px-2 py-1 text-sm font-medium text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-line-strong`
  - 图标：16×16 细线条 SVG 左箭头（`viewBox="0 0 16 16"`, `className="size-4 shrink-0"`, `aria-hidden="true"`, `stroke="currentColor"`, `strokeWidth="1.75"`, `strokeLinecap="round"`, `strokeLinejoin="round"`），替代字符 `←`。
  - 文字：`<span className="shrink-0">{t("chat.side.back")}</span>`
- **父会话标题（当 `parentTitle` 非空时渲染）**：
  - 轻分隔符：`<span aria-hidden="true" className="shrink-0 text-xs text-fg-faint">/</span>`
  - 标题文本：`<span data-side-parent-title="" title={parentTitle} className="min-w-0 truncate text-xs text-fg-subtle">{parentTitle}</span>`
  - 超长标题单行截断，不撑宽栏位、不挤压返回按钮和右侧徽标。

### 3. 右侧区域：`/side` 上下文徽标

- `<span data-side-badge="" className="shrink-0 rounded-full border border-line bg-panel/80 px-2 py-0.5 font-mono text-[11px] leading-4 text-fg-subtle">/side</span>`
- 使用语义色 token（`border-line`、`bg-panel/80`、`text-fg-subtle`），在深浅双主题下均保持温和对比度且不抢主体。

### 4. 解耦侧栏宽度

- 从 `SideBackBar.tsx` 移除 `useSyncExternalStore` 及 `currentSidebarWidth` / `subscribeSidebarWidth` 导入；
- 不再在按钮上设置内联 `style={{ width, maxWidth: "100%" }}`。

## 组件接口与兼容性

- `SideBackBar` 的 props 签名不变：`{ parentTitle: string | null; onBack: () => void }`；
- `MainLayout.tsx` 中调用方式不变；
- `App.test.tsx` 中 `screen.getByRole("button", { name: "返回主会话" })` 断言继续完全兼容。

## 测试与验收标准

1. **单元测试（`desktop/src/components/SideBackBar.test.tsx`）**：
   - 可点击返回按钮、稳定无障碍名（有无 `parentTitle` 及超长 `parentTitle` 时 `aria-label` 均为「返回主会话」）；
   - 有 `parentTitle` 时渲染分隔符 `/` 与截断父标题，且 `title` 属性包含完整提示；无 `parentTitle` 时不渲染父标题节点；
   - 渲染 SVG 返回图标（不再使用字符 `←`）与右侧 `/side` 徽标；
   - 按钮不再绑定内联 `width`（不随 `publishSidebarWidth` 改变）。
2. **全量前端与类型检查**：
   - `desktop` 下 `npx vitest run src/components/SideBackBar.test.tsx`、`npx tsc --noEmit`、`npm test` 通过；
   - `yi-agent-rs` 下 `just ci` 全绿（按仓库提交规范）。
3. **视觉检查**：
   - 在深色和浅色主题下确认顶部上下文栏与正文 `max-w-3xl` 对齐、悬停反馈自然、超长标题截断正常。
