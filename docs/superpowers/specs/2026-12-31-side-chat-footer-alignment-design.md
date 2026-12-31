# Side Chat 底栏对齐主会话页面设计（Side Chat Footer Alignment）

日期：2026-12-31
状态：已确认

## 1. 背景与根因

桌面端打开右侧 side chat 面板时，主会话页面底部有状态栏（`StatusBar`），而 side chat 画面底部直接到输入框边缘结束、没有底栏，导致左右两栏在底部呈现明显的 41px 高度落差与视觉割裂。

### 根因定位

1. **主会话底栏仅挂在 `.app-main` 列内**：
   - `StatusBar`（`desktop/src/components/StatusBar.tsx:361`）使用共享高度 token `h-[var(--app-footer-height)]`（`desktop/src/index.css:126` 定义为 `41px`），并带有 `shrink-0 border-t border-line bg-panel`。
   - 它由 `desktop/src/components/MainLayout.tsx:1596` 渲染在 `.app-main` 列（`:1174`）最底部。
   - 左侧会话栏底栏（`desktop/src/components/ThreadSidebar.tsx:2767-2770`，`[data-sidebar-footer]`）同样复用 `h-[var(--app-footer-height)] shrink-0 border-t border-line`，因此左栏与主区底部分隔线严格齐平。
2. **桌面端 side chat 挂在并列的右侧详情列内，容器本身没有底栏**：
   - 桌面端 side chat 不走主列整页切换（`desktop/src/App.tsx:2677-2684` 仅在移动端将 `conversation.kind` 切为 `"side"`；移动端 side chat 位于 `.app-main` 内，因此已有主 `StatusBar`）。
   - 桌面端 `SideChatPanel` 通过 `ThreadDetailPanel` 渲染为 `.app-main` 的兄弟列（`desktop/src/components/MainLayout.tsx:1096, 1677-1793`；`desktop/src/components/ThreadDetailPanel.tsx:610, 776, 804-811`）。
   - `SideChatPanel`（`desktop/src/components/SideChatPanel.tsx:219-356`）在输入区容器（`:239-354`）之后直接结束，没有任何底部占位/底栏元素。

## 2. 目标与非目标

### 目标

- 在 `SideChatPanel` 最底部新增一个空底栏元素，视觉与高度严格对齐主会话页面 `StatusBar`：
  - 复用共享高度 token `h-[var(--app-footer-height)]`（`41px`）与 `shrink-0`，保证在深浅色主题、任意窗口高度下与主会话 `StatusBar` 顶缘（`border-t`）严格齐平（`deltaTop === 0`）。
  - 使用与 `StatusBar` 一致的语义样式：`border-t border-line bg-panel`，使左侧栏底栏、主区 `StatusBar` 与右侧 side chat 底栏在视觉上连成一条连续底栏。
  - 当前底栏不放任何内容；标记 `aria-hidden="true"` 避免对屏幕阅读器产生空噪声，同时提供稳定只读属性 `data-side-chat-footer=""`（与 `[data-sidebar-footer]` 对应）供单测与浏览器几何探针定位。
- 更新 `desktop/src/index.css:125` 中 `--app-footer-height` 的注释，说明三栏底栏共享该变量。
- 补齐单元测试与真实浏览器几何/截图验证（`desktop/scripts/browser/quote-side-chat.tsx`），证明主区 `StatusBar` 与 side chat 底栏在真实渲染下高度均为 41px、顶缘 `deltaTop === 0`、深浅色背景一致。

### 非目标

- **不**将底栏放在 `ThreadDetailPanel` 的 `<aside>` 外壳上：文件浏览、代码/Markdown/PDF 预览、实时预览等其他右栏标签页不需要 41px 空底栏，底栏仅属于 `SideChatPanel`（切换至其他标签页时随 `data-side-chat-pane-host` 一同 `hidden`）。
- **不**在 side chat 底栏中添加任何文案、按钮或状态指示器（后续如有需要再单独扩展）。
- **不**给 side chat 底栏添加 `.app-statusbar` 类名：该类名是移动端单行规则的 CSS hook（`desktop/src/index.css:604-606`），且被 `StatusBar.test.tsx` 与 `home-page.tsx` 用于唯一定位主状态栏。
- **不**改动 `SideChatPanel.tsx:239` 既有的输入区顶部分隔线（`border-t border-line`）及 `ChatView` 的滚动容器结构。
- **不**改动移动端 side chat 布局、i18n 文案或 Rust 后端。

## 3. 详细设计

### 3.1 `SideChatPanel` 布局与 DOM 结构（`desktop/src/components/SideChatPanel.tsx`）

当前 `.app-main` 与 `ThreadDetailPanel` 的 `<aside>` 同为 `.app-shell > .flex.min-h-0.flex-1.flex-row` 的直接子列，且从 `<aside>` 到 `SideChatPanel` 根节点每一层均为 `flex min-h-0 flex-1 flex-col` 且无底部 padding/border，因此 `SideChatPanel` 的底缘与 `.app-main` 的底缘天然齐平。

在 `SideChatPanel.tsx` 输入区容器（`:239-354`）之后、根节点 `</div>`（`:355`）之前，新增底栏元素：

```tsx
      <div
        data-side-chat-footer=""
        aria-hidden="true"
        className="flex h-[var(--app-footer-height)] shrink-0 items-center border-t border-line bg-panel px-3"
      />
```

布局与滚动影响分析：
- 根节点 `[data-testid="side-chat-panel"]` 是 `flex min-h-0 flex-1 flex-col bg-surface`。
- 转录宿主（`:224`）是 `flex min-h-0 flex-1 flex-col overflow-hidden`，内部 `ChatView` 滚动容器自动吸收减去 41px 后的剩余高度，不会把底栏推入滚动区，也不会溢出视口。
- Tailwind preflight 全局 `box-sizing: border-box`，`border-t` 包含在 `41px` 总高度内，与 `StatusBar.tsx:361` 和 `ThreadSidebar.tsx:2769` 行为一致。
- `bg-panel` 与 `border-line` 为语义主题 token（`desktop/src/index.css:20, 42, 140, 160`），深浅色主题自动同步，无需硬编码颜色。

### 3.2 CSS 注释更新（`desktop/src/index.css`）

将 `desktop/src/index.css:125` 注释从：

```css
  /* 左右底栏（侧栏设置区与主区 StatusBar）共享高度，保证两侧 border-t 严格齐平。 */
```

更新为：

```css
  /* 底部三栏（侧栏设置区、主区 StatusBar、侧边聊天底栏）共享高度，保证底栏 border-t 严格齐平。 */
```

### 3.3 测试与可视化验收方案

1. **组件单元测试（`desktop/src/components/SideChatPanel.test.tsx`）**：
   - 断言 `[data-side-chat-footer]` 存在且为空容器、`aria-hidden="true"`。
   - 断言 class 列表包含 `h-[var(--app-footer-height)]`、`shrink-0`、`border-t`、`border-line`、`bg-panel`，且不包含 `app-statusbar`。
   - 断言底栏是 `[data-testid="side-chat-panel"]` 的最后一个直接子元素（位于输入区之后、转录滚动容器之外）。
2. **浏览器几何与视觉夹具（`desktop/scripts/browser/quote-side-chat.tsx`）**：
   - 在 `.app-main` 底部挂载真实 `StatusBar`（参考 `home-page.tsx:391-398`）。
   - 将右侧 `SideChatPanel` 放入带有 `border-l border-line` 的 `w-[380px] shrink-0 flex min-h-0 flex-col` 包装容器（模拟 `ThreadDetailPanel` 的 `<aside>`）。
   - 在 `window.quoteProbe` 上新增 `footerAlignment()` 方法（与 `home-page.tsx:236-255` 同风格），测量 `.app-statusbar` 与 `[data-side-chat-footer]` 的 `top`、`height`、`deltaTop` 以及两者计算后的 `backgroundColor`。
   - 使用 `cd desktop && npm run shot -- --page quote-side-chat`（配合 `quoteProbe.side()`）在深色与浅色主题下截图目检并核验 `deltaTop === 0`、高度均为 `41`、背景色一致。
